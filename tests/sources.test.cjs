// Sources, the files of a captured source map: when the tab is there, what the
// list shows and asks for, and the colours of a file. What a map says is read
// by the server and tested in src/source_maps.rs.
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { hasSources, createController } = require("../web/sources.js");
const { fileLanguage } = require("../web/agent-code.js");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const read = (name) => fs.readFileSync(path.join(__dirname, "..", name), "utf8");

test("Sources is there for a map that has texts, and for a script with one inside", () => {
  const map = '{"version":3,"sources":["a.ts"],"mappings":"AAAA"';
  for (const [name, body, expected, more] of [
    ["webpack", `${map},"sourcesContent":["let a"]}`, true],
    ["with spaces", `${map},\n  "sourcesContent": [\n    "let a"\n  ]\n}`, true],
    ["a prefix against scripts", `)]}'\n${map},"sourcesContent":["let a"]}`, true],
    ["the first file has no text", `${map},"sourcesContent":[null, null,"let a"]}`, true],
    ["sections, of which the second has texts", `{"version":3,"sections":[{"map":${map},"sourcesContent":[null]}},{"map":${map},"sourcesContent":["a"]}}]}`, true],
    ["cut off in a text", `${map},"sourcesContent":["let`, true],
    ["no texts", `${map}}`, false],
    ["only null", `${map},"sourcesContent":[null,null]}`, false],
    ["an empty list", `${map},"sourcesContent":[]}`, false],
    ["a script that names its map", "a()\n//# sourceMappingURL=a.js.map", false],
    ["a script with the map inside", "a()\n//# sourceMappingURL=data:application/json;base64,e30=", true],
    ["the older way to say so", "a()\n//@ sourceMappingURL=data:application/json;base64,e30=", true],
    ["a script that looks for such a line", 'find("sourceMappingURL=data:")', false],
    ["a chunk of webpack's development server", 'eval("a()\\n//# sourceMappingURL=data:application/json;charset=utf-8;base64,eyJ9\\n//# sourceURL=webpack-internal:///./src/a.ts\\n")', false],
    ["a bundler that has the comment in a text", 'n+="\\n//# sourceMappingURL=data:application/json;base64,".concat(btoa(o))', false],
    ["the map of a library, in a script that names its own", "a()\n//# sourceMappingURL=data:application/json;base64,e30=\nb()\n//# sourceMappingURL=index.js.map", false],
    ["such a text after the map", 'a()\n//# sourceMappingURL=data:application/json;base64,e30=\nb("//# sourceMappingURL=a b")', true],
    ["a page", "<p>sourcesContent</p>", false],
    ["nothing", "", false],
    ["a long map that stayed compressed", "H4sI", true, { body_encoding: "base64" }],
  ]) assert.equal(hasSources({ body_preview: body, ...more }, "/a.js.map?v=1"), expected, name);
  assert.equal(hasSources({ body_preview: "iVBO", body_encoding: "base64" }, "/a.png"), false);
  assert.equal(hasSources(undefined, "/"), false);
});

// As much of an element as the list uses.
function element(tag = "div") {
  const node = {
    tag, attributes: {}, listeners: {}, children: [], dataset: {}, style: {}, hidden: false, parentElement: null, scrollTop: 0, clientHeight: 0, value: "", checked: false,
    classList: { names: new Set(), add(name) { this.names.add(name); }, remove(name) { this.names.delete(name); } },
    setAttribute(name, value) { node.attributes[name] = String(value); if (name in { type: 1, id: 1 }) node[name] = value; },
    removeAttribute(name) { delete node.attributes[name]; },
    addEventListener(kind, run) { node.listeners[kind] = run; },
    append(...all) { for (const child of all) { if (typeof child === "object") child.parentElement = node; node.children.push(child); } },
    prepend(child) { child.parentElement = node; node.children.unshift(child); },
    replaceChildren(...all) { node.children = []; node.append(...all); },
    remove() { node.parentElement.children = node.parentElement.children.filter((child) => child !== node); node.parentElement = null; },
    closest() { return node; },
    get firstElementChild() { return node.children[0]; },
    get offsetHeight() { return 20; },
    all(is) { return [...(is(node) ? [node] : []), ...node.children.flatMap((child) => child.all?.(is) || [])]; },
    text() { return (node.textContent ?? "") + node.children.map((child) => (typeof child === "string" ? child : child.text())).join(" "); },
  };
  return node;
}

function fixture(t, answers) {
  const before = globalThis.document;
  globalThis.document = { createElement: element };
  t.after(() => { globalThis.document = before; });
  const f = { shell: element(), asked: [], drawn: 0, waiting: [], tabs: {} };
  f.controller = createController({
    shell: f.shell,
    inTab: (id) => Object.values(f.tabs).flat().includes(id),
    changed: () => { f.drawn += 1; },
    load: (id, name) => {
      f.asked.push(name ? `${id} ${name}` : id);
      if (f.hold) return new Promise((resolve) => f.waiting.push(() => resolve(answers(id, name))));
      return Promise.resolve().then(() => answers(id, name));
    },
  });
  f.show = (id, tab) => f.controller.show({ id }, tab);
  const part = (className) => f.shell.all((node) => node.className === className);
  // The name can be in two parts, with nothing between them.
  const words = ({ children: [name, folder] }) => `${name.children.map((it) => it.text()).join("")} ${folder.text()}`;
  f.rows = () => part("source-file").map(words);
  f.chosen = () => part("source-file").filter((row) => row.attributes["aria-selected"] === "true").map(words)[0];
  f.part = (className) => part(className)[0];
  f.input = (type) => f.shell.all((node) => node.tag === "input" && node.attributes.type === type)[0];
  f.key = (key, target = f.part("source-list")) => {
    const event = { key, target, stopped: false, preventDefault() { event.stopped = true; } };
    f.part("source-files").listeners.keydown(event);
    return event.stopped;
  };
  f.click = (at) => f.part("source-rows").listeners.click({ target: part("source-file")[at] });
  return f;
}
const file = (name, library = false) => ({ name, source: `webpack://shop/./${name}`, size: 1, ...(library && { library }) });
const shop = [file("src/App.tsx"), file("src/api/client.ts"), file("src/api/orders.ts"), file("node_modules/react/index.js", true)];
const answer = (files, more) => (_id, name) => ({ files: name ? [{ name, text: `text of ${name}` }] : files, ...more });

test("the first file of the app is open, and the libraries are behind a switch", async (t) => {
  const f = fixture(t, answer(shop));
  assert.deepEqual(f.show("m"), { text: "Loading the files…", name: "" });
  assert.equal(f.controller.file(), null, "nothing to copy yet");
  await settle();
  assert.deepEqual(f.show("m"), { text: "text of src/App.tsx", name: "src/App.tsx" });
  assert.deepEqual(f.asked, ["m", "m src/App.tsx"], "a redraw of the pane asks nothing again");
  assert.deepEqual(f.rows(), ["App.tsx src", "client.ts src/api", "orders.ts src/api"]);
  assert.equal(f.part("source-file").attributes.title, "webpack://shop/./src/App.tsx");
  assert.ok(f.part("pane-search").hidden, "four files need no filter");
  const libraries = f.input("checkbox");
  libraries.checked = true;
  libraries.listeners.change();
  assert.deepEqual(f.rows().at(-1), "index.js node_modules/react");
  f.click(3);
  await settle();
  assert.equal(f.controller.file().name, "node_modules/react/index.js");
});

test("a map of libraries alone shows them, without a switch", async (t) => {
  const f = fixture(t, answer([file("node_modules/a.js", true)]));
  f.show("m");
  await settle();
  assert.deepEqual(f.rows(), ["a.js node_modules"]);
  assert.ok(f.part("source-files-head").hidden);
});

test("the arrow keys go through the files and stop at the ends", async (t) => {
  const f = fixture(t, answer(shop));
  f.show("m");
  await settle();
  assert.ok(f.key("ArrowDown"), "the table of requests must not move with it");
  assert.equal(f.chosen(), "client.ts src/api");
  f.key("End");
  assert.equal(f.chosen(), "orders.ts src/api");
  f.key("ArrowDown");
  assert.equal(f.chosen(), "orders.ts src/api");
  f.key("Home");
  f.key("ArrowUp");
  assert.equal(f.chosen(), "App.tsx src");
  assert.equal(f.key("Home", f.input("search")), false, "Home belongs to the text in the filter");
  assert.equal(f.key("a"), false);
  await settle();
  assert.equal(f.controller.file().name, "src/App.tsx");
});

test("files that a held key goes past are not asked for", async (t) => {
  const f = fixture(t, answer(shop));
  f.show("m");
  await settle();
  f.hold = true;
  f.asked = [];
  f.click(1);
  f.key("ArrowDown");
  f.key("ArrowUp");
  f.key("ArrowDown");
  assert.deepEqual(f.asked, ["m src/api/client.ts"]);
  f.waiting.shift()();
  await settle();
  assert.equal(f.controller.file().name, "src/App.tsx", "the text of a file that is not chosen any more is not shown");
  f.waiting.shift()();
  await settle();
  assert.deepEqual(f.asked, ["m src/api/client.ts", "m src/api/orders.ts"]);
  assert.equal(f.controller.file().name, "src/api/orders.ts");
});

test("another record has its own files, and a late answer for the first is dropped", async (t) => {
  const f = fixture(t, (id, name) => ({ files: [name ? { name, text: `${id}: ${name}` } : file(`${id}.ts`)] }));
  f.hold = true;
  f.show("one");
  f.show("two");
  const [one, two] = f.waiting.splice(0);
  two();
  await settle();
  f.waiting.shift()();
  one();
  await settle();
  assert.deepEqual(f.rows(), ["two.ts "]);
  assert.deepEqual(f.show("two"), { text: "two: two.ts", name: "two.ts" });
  assert.equal(f.waiting.length, 0);
});

test("a map of 5,000 files draws the rows in view and can be filtered", async (t) => {
  const f = fixture(t, answer(Array.from({ length: 5000 }, (_, at) => file(`src/file${String(at).padStart(4, "0")}.ts`))));
  f.show("m");
  await settle();
  const list = f.part("source-list");
  list.clientHeight = 200;
  list.scrollTop = 50_000;
  list.listeners.scroll();
  assert.ok(f.rows().length < 60, `${f.rows().length} rows`);
  assert.ok(f.rows().includes("file2500.ts src"));
  f.key("End");
  assert.equal(list.scrollTop, 5000 * 20 - 200, "the chosen row comes into view");
  const filter = f.input("search");
  assert.equal(filter.parentElement.hidden, false);
  filter.value = "FILE123";
  filter.listeners.input();
  assert.equal(f.rows().length, 10);
  f.key("ArrowDown", filter);
  assert.equal(f.chosen(), "file1230.ts src");
  filter.value = "nothing";
  filter.listeners.input();
  assert.equal(f.part("source-rows").text(), "No matches");
  f.key("ArrowDown", filter);
});

test("a long name keeps its end, and the title of its row has all of it", async (t) => {
  const long = "a-screen-of-the-settings-".repeat(12);
  const names = {
    [`${long}10.stories.tsx`]: "s-10.stories.tsx",
    [`${long}11.stories.tsx`]: "s-11.stories.tsx",
    // All of its hash, which is one of the extensions.
    [`${long}.3f9a8b7c.js`]: "ngs-.3f9a8b7c.js",
    "main.3f9a8b7c.js": "main.3f9a8b7c.js",
    // No more than a narrow list has room for.
    [`page.${"0123456789abcdef".repeat(3)}.chunk.js`]: "9abcdef.chunk.js",
    [`${long}Makefile`]: "kefile",
    [`${long}...`]: "tings-...",
    [".".repeat(40)]: ".".repeat(16),
    // The start has to have room in a list of 110 pixels, or these are one name.
    "login-form.component.spec.ts": "omponent.spec.ts",
    "summary of today.ts": "\u00a0today.ts",
    "x🧪34567.tsx": "34567.tsx",
    "App.tsx": "App.tsx",
  };
  const f = fixture(t, answer(Object.keys(names).map((name) => file(`src/${name}`))));
  f.show("m");
  await settle();
  const rows = f.shell.all((node) => node.className === "source-file");
  const parts = rows.map(({ children: [name] }) => name.children.map((part) => part.textContent));
  assert.deepEqual(parts.map((all) => all.at(-1)), Object.values(names));
  assert.deepEqual(parts.map((all) => all.join("").replaceAll("\u00a0", " ")), Object.keys(names), "nothing is lost");
  assert.equal(rows[0].attributes.title, `webpack://shop/./src/${long}10.stories.tsx`);
  assert.equal(rows[0].attributes["aria-label"], `src/${long}10.stories.tsx`, "a reader says it whole");
});

test("the pane says why there are no files, and what is missing", async (t) => {
  const failed = fixture(t, () => { throw new Error("The session is not there."); });
  failed.show("m");
  await settle();
  assert.deepEqual(failed.show("m"), { text: "The session is not there.", name: "" });
  assert.equal(failed.controller.file(), null);
  const cut = fixture(t, answer(shop, { partial: true }));
  cut.show("m");
  assert.ok(cut.part("render-banner").hidden);
  await settle();
  assert.equal(cut.part("render-banner").hidden, false);
});

test("a file that is slow to come says nothing over a row without files", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const soon = () => new Promise((resolve) => setImmediate(resolve));
  const f = fixture(t, (id, name) => answer(id === "large" ? shop : [])(id, name));
  f.hold = true;
  f.show("large");
  f.waiting.shift()();
  await soon();
  t.mock.timers.tick(400);
  assert.equal(f.show("large").text, "Loading the file…");
  f.click(1);
  f.waiting.shift()();
  await soon();
  assert.deepEqual(f.asked.slice(1), ["large src/App.tsx", "large src/api/client.ts"]);
  f.show("cut");
  f.waiting.pop()();
  await soon();
  const none = { text: "The source map has no source in it.", name: "" };
  assert.deepEqual(f.show("cut"), none);
  t.mock.timers.tick(400);
  assert.deepEqual(f.show("cut"), none);
  f.waiting.shift()();
  await soon();
  assert.deepEqual(f.show("cut"), none);
});

test("a file that could not be read is no file, and a click asks for it again", async (t) => {
  let fails = true;
  const f = fixture(t, (id, name) => {
    if (name && fails) throw new Error("Could not read the source map.");
    return answer(shop)(id, name);
  });
  f.show("m");
  await settle();
  assert.deepEqual(f.show("m"), { text: "Could not read the source map.", name: "" });
  assert.equal(f.controller.file(), null, "Copy file must not copy an error");
  fails = false;
  f.click(0);
  await settle();
  assert.equal(f.show("m").text, "text of src/App.tsx");
  f.click(0);
  assert.deepEqual(f.asked, ["m", "m src/App.tsx", "m src/App.tsx"], "a file that is there is not read again");
});

test("the files of a row are read in the session of its list", async () => {
  const asked = [];
  let session = "A", load;
  const c = loadFunctions(["historySources"], {
    URLSearchParams, _historySources: null, els: { responseViewCM: { closest: () => null } }, renderMessagePanes() {}, requireOkResponse: async () => {},
    currentSessionId: () => session,
    SniperSources: { createController: (given) => { ({ load } = given); return given; } },
    fetch: async (url) => { asked.push(url); return { json: () => ({}) }; },
  });
  c.historySources();
  await load("one");
  session = "B";
  await load("one", "a&b.ts");
  await load("two");
  assert.deepEqual(asked, ["one/source-map?session_id=A", "one/source-map?session_id=A&file=a%26b.ts", "two/source-map?session_id=B"].map((it) => `/api/transactions/${it}`));
});

test("another view takes the list away, and it comes back as it was", async (t) => {
  const f = fixture(t, answer(shop));
  f.show("m");
  await settle();
  f.click(2);
  await settle();
  f.controller.hide();
  assert.equal(f.shell.children.length, 0);
  assert.equal(f.shell.classList.names.size, 0);
  assert.equal(f.controller.file(), null, "Copy file is not offered for another view");
  assert.equal(f.show("m").name, "src/api/orders.ts");
  assert.equal(f.chosen(), "orders.ts src/api");
});

test("a response that is in a tab opens at the file that was chosen last", async (t) => {
  const many = Array.from({ length: 20 }, (_, at) => file(`src/f${at}.ts`));
  const f = fixture(t, answer([...many, file("node_modules/a.js", true)]));
  const go = async (id, tab) => { f.show(id, tab); await settle(); };
  f.tabs = { one: ["a", "b"], two: ["c"], copy: ["a"] };
  await go("a", "one");
  f.click(5);
  const filter = f.input("search");
  filter.value = "f1";
  filter.listeners.input();
  await go("c", "two");
  assert.equal(filter.value, "", "it is of the other tab");
  assert.equal(f.chosen(), "f0.ts src");
  f.click(7);
  await go("a", "one");
  assert.deepEqual([f.chosen(), f.controller.file().name, filter.value], ["f5.ts src", "src/f5.ts", ""]);
  filter.value = "f1";
  await go("a", "copy");
  assert.deepEqual([f.chosen(), filter.value], ["f5.ts src", ""], "a copy of the tab has the same response");
  // An earlier send of the same tab.
  await go("b", "one");
  assert.equal(f.chosen(), "f0.ts src");
  await go("c", "two");
  assert.equal(f.chosen(), "f7.ts src");
  // It is behind the switch now.
  const libraries = f.input("checkbox");
  libraries.checked = true;
  libraries.listeners.change();
  f.key("End");
  assert.equal(f.chosen(), "a.js node_modules");
  await go("a", "one");
  libraries.checked = false;
  libraries.listeners.change();
  await go("c", "two");
  assert.equal(f.chosen(), "f0.ts src");
  // The tab is closed, or a row of HTTP is left, which is in none.
  f.click(7);
  f.tabs = { one: ["a"] };
  await go("a", "one");
  await go("c", "two");
  assert.equal(f.chosen(), "f0.ts src");
});

test("Replay's tabs say which responses they have still", () => {
  let given;
  const [a, b, c] = ["a", "b", "c"].map((id) => ({ id }));
  const app = loadFunctions(["replaySources"], {
    _replaySources: null, renderReplayViewContent() {}, els: { replayResponseCM: { closest: () => null } },
    state: { replayTabs: [{ type: "websocket" }, { responseRecord: a, historyEntries: [{ responseRecord: b }, { responseRecord: null }] }] },
    SniperSources: { createController: (options) => { given = options; return given; } },
  });
  app.replaySources();
  assert.deepEqual([a, b, c].map(({ id }) => given.inTab(id)), [true, true, false]);
});

test("Replay's response has the same list, only where the answer has a source map", () => {
  const map = { id: "map", path: "/a.js.map", response: { headers: [], body_preview: '{"sourcesContent":["let a"]}' } };
  const page = { id: "page", path: "/", response: { headers: [], body_preview: "<p>hello</p>" } };
  const tab = { id: "t", responseRecord: map }, made = [], lists = [];
  const files = {
    show(record) { lists.push(record.id); return this.now; }, hide() { lists.push("hidden"); }, now: { text: "Loading the files…", name: "" },
  };
  class CodeView {
    view = { scrollDOM: {} };
    constructor(_container, options) { made.push(options.sourceName ?? "message"); }
    setContent(text) { this.text = text; }
    applySearch() { return {}; }
    destroy() {}
  }
  const c = loadFunctions(["renderReplayResponseView", "shownResponseView", "responseRenders"], {
    state: { replayMessageViews: { response: "sources" } }, els: { replayResponseCM: { closest: () => null } }, getActiveReplayTab: () => tab,
    SniperCodeView: CodeView, _replayResponseCMView: null, _replayResponseCMMode: null, syncReplayResponsePreview() {},
    SniperSources: { hasSources, createController: () => files },
  });
  c.renderReplayResponseView("the map");
  assert.equal(c._replayResponseCMView.text, "Loading the files…");
  files.now = { text: "let a", name: "src/a.ts" };
  c.renderReplayResponseView("the map");
  assert.equal(c._replayResponseCMView.text, "let a");
  files.now = { text: "let b", name: "src/b.ts" };
  c.renderReplayResponseView("the map");
  assert.deepEqual(made, ["", "src/a.ts", "src/b.ts"], "each file has an editor of its own, with its colours");
  tab.responseRecord = page;
  c.renderReplayResponseView("the page");
  assert.equal(c._replayResponseCMView.text, "the page");
  tab.responseRecord = null;
  c.renderReplayResponseView("Cancelled.");
  assert.equal(c._replayResponseCMView.text, "Cancelled.");
  assert.deepEqual(lists, ["map", "map", "map", "hidden", "hidden"]);
  assert.deepEqual(made.slice(3), ["message"]);
});

test("Replay has the tab Sources for an answer with a source map, and Pretty for the next one", () => {
  const tabs = ["pretty", "raw", "sources"].map((replayView) => {
    const names = new Set();
    return { dataset: { replayTarget: "response", replayView }, hidden: false, names, classList: { toggle: (name, on) => (on ? names.add(name) : names.delete(name)) } };
  });
  const tab = { responseRecord: { path: "/a.js.map", response: { body_preview: '{"sourcesContent":["let a"]}' } } };
  const c = loadFunctions(["renderReplayViewTabs", "shownResponseView", "responseRenders"], {
    state: { replayMessageViews: { request: "pretty", response: "sources" } }, document: { querySelectorAll: () => tabs }, getActiveReplayTab: () => tab, SniperSources: { hasSources },
  });
  const shown = () => { c.renderReplayViewTabs(); return tabs.filter((it) => !it.hidden).map((it) => it.dataset.replayView + (it.names.has("active") ? "*" : "")); };
  assert.deepEqual(shown(), ["pretty", "raw", "sources*"]);
  tab.responseRecord = { path: "/", response: { body_preview: "<p>hello</p>" } };
  assert.deepEqual(shown(), ["pretty*", "raw"]);
  tab.responseRecord = null;
  assert.deepEqual(shown(), ["pretty*", "raw"]);
});

test("a list that is out of sight draws nothing, and two lists have no id in common", async (t) => {
  const f = fixture(t, answer(shop)), other = fixture(t, answer(shop));
  f.show("m");
  other.show("m");
  await settle();
  assert.equal(f.drawn, 1);
  f.hold = true;
  f.click(1);
  f.controller.hide();
  f.waiting.shift()();
  await settle();
  assert.equal(f.drawn, 1, "another view, and its search, stay where they are");
  assert.equal(f.show("m").name, "src/api/client.ts");
  const ids = (from) => from.shell.all((node) => node.className === "source-file").map((row) => row.id);
  assert.deepEqual(ids(f).filter((id) => ids(other).includes(id)), []);
  assert.ok(ids(f).includes(f.part("source-list").attributes["aria-activedescendant"]));
});

test("the colours of a file go over its lines", () => {
  const colours = (name, lines) => {
    const { read } = fileLanguage(name, {});
    let open = null;
    return lines.map((line) => {
      const got = read(line, open);
      ({ open } = got);
      return got.tokens.map((token) => `${token.cls.replace("token-", "")} ${line.slice(token.from, token.to)}`);
    });
  };
  assert.deepEqual(colours("src/a.tsx (2)", ["/* isn't", "it */ const a = b / c / d;", "const q = `select", "${a}` + 'x';"]), [
    ["version /* isn't"], ["version it */", "js-keyword const"], ["js-keyword const", "js-string `select"], ["js-string ${a}`", "js-string 'x'"],
  ]);
  // A slash is one of a pattern only where a value can begin.
  assert.deepEqual(colours("a.js", ['s.replace(/["/]/g, "")', "return /`/.test(s)", "(a) / b / c", "<p>Don't</p>"]), [
    ['js-string /["/]/g', 'js-string ""'], ["js-keyword return", "js-string /`/"], [], [],
  ]);
  assert.equal(fileLanguage("LICENSE", {}), undefined);
  for (const name of ["a.vue", "a.scss", "a.py", "a.json"]) assert.ok(fileLanguage(name, { line: () => [] }), name);
});

test("a body that the editor cannot take whole shows its start", () => {
  const state = { messageViews: { response: "raw" }, showOriginal: {} };
  const c = loadFunctions(["buildMessagePresentation", "buildRawResponse", "buildRawResponseHead", "renderBody", "safeDecodeBase64", "normalizedHeaders",
    "shownResponseView", "responseRenders", "formatSize"], { state, LONGEST_SHOWN_BODY: 10 });
  const shown = (body) => c.buildMessagePresentation("response", { status: 200, response: { headers: [], body_preview: body } });
  assert.equal(shown("0123456789"), "HTTP/1.1 200\n\n0123456789");
  assert.equal(shown("0123456789abcde"), "HTTP/1.1 200\n\n0123456789\n\n[first 10 B of 15 B shown]");

  const given = {};
  const file = { text: "0123456789abcde", name: "a.ts" };
  const pane = loadFunctions(["renderMessagePanes", "formatSize"], {
    state: { ...state, selectedRecord: { id: "m" }, messageSearch: {} }, els: {}, LONGEST_SHOWN_BODY: 10, shownHistoryResponseView: () => "sources", recordPageUrl: () => "",
    buildMessagePresentation: () => "", historySources: () => ({ show: () => file }),
    getHistoryPacketViewer: () => ({ update(side, text, options) { given[side] = { text, source: options.source }; } }),
  });
  pane.renderMessagePanes();
  assert.equal(given.response.text, "0123456789\n\n[first 10 B of 15 B shown]");
  assert.equal(file.text, "0123456789abcde", "Copy file copies all of it");
});

test("the page has the tab in HTTP's response and in Replay's, hidden, and the script before app.js", () => {
  const html = read("web/index.html");
  const response = html.slice(html.indexOf('id="responseColumn"'), html.indexOf('id="responseViewCM"'));
  const button = /data-view="sources"( title="[^"]*" hidden>Sources<)/.exec(response);
  assert.ok(button);
  assert.ok(html.includes(`data-replay-target="response" data-replay-view="sources"${button[1]}`), "in Replay, in the same words");
  assert.ok(html.indexOf('src="/sources.js"') > 0 && html.indexOf('src="/sources.js"') < html.indexOf('src="/app.js"'));
});
