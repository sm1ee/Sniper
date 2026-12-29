const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { createController, drawable, fitImage, prose } = require("../web/agent.js");
const { codeLanguage, fileLanguage } = require("../web/agent-code.js");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
// One left running would keep this process from ending.
const every = globalThis.setInterval;
globalThis.setInterval = (...args) => every(...args).unref();
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));
// Each frame at once, unless a test keeps them.
globalThis.requestAnimationFrame = (run) => run();
// Until what was typed is asked about.
const pause = () => new Promise((resolve) => setTimeout(resolve, 320));

// As much of a DOM as the panel uses.
class Node {
  constructor(tag = "div") {
    Object.assign(this, { tag, children: [], parent: null, own: "", listeners: {}, attributes: {}, className: "", value: "", style: {}, scrollHeight: 0, scrollTop: 0, clientHeight: 0 });
    this.classList = {
      contains: (name) => this.className.split(" ").includes(name),
      toggle: (name, on) => {
        const names = new Set(this.className.split(" ").filter(Boolean));
        if (on) names.add(name); else names.delete(name);
        this.className = [...names].join(" ");
      },
    };
  }
  set textContent(text) { this.children = []; this.own = text; }
  get textContent() { return this.own + this.children.map((child) => child.textContent).join(""); }
  append(...nodes) { for (const node of nodes) { node.parent?.children.includes(node) && node.remove(); node.parent = this; this.children.push(node); } }
  insertBefore(node, before) { node.parent = this; this.children.splice(this.children.indexOf(before), 0, node); }
  replaceChildren(...nodes) { this.own = ""; this.children = []; this.append(...nodes); }
  remove() { this.parent.children = this.parent.children.filter((child) => child !== this); }
  replaceWith(node) { const { parent } = this; node.parent?.children.includes(node) && node.remove(); node.parent = parent; parent.children[parent.children.indexOf(this)] = node; }
  setAttribute(name, value) { this.attributes[name] = value; }
  addEventListener(kind, run) { (this.listeners[kind] ||= []).push(run); }
  fire(kind, event = {}) {
    const given = { preventDefault() { given.prevented = true; }, stopPropagation() {}, currentTarget: this, ...event };
    for (const run of this.listeners[kind] || []) run(given);
    return given;
  }
  focus() { Node.focused = this; }
  contains(node) { return node === this || this.children.some((child) => child.contains(node)); }
  // Where a test puts it, as far down as the log is scrolled.
  getBoundingClientRect() { const top = (this.at || 0) - (this.parent?.scrollTop || 0); return { top, bottom: top + this.clientHeight }; }
  all(test) { return this.children.flatMap((child) => [...(test(child) ? [child] : []), ...child.all(test)]); }
}

// As much of XML as a drawing here has.
globalThis.DOMParser = class {
  parseFromString(text) {
    const document = { children: [], inside: [] }, open = [document];
    for (const [, closes, tagName, given, alone, words] of text.matchAll(/<(\/?)([\w:]+)([^>]*?)(\/?)>|([^<]+)/g)) {
      if (words) { open[0].inside.push(words); continue; }
      if (closes) { if (open.shift().tagName !== tagName) open[0] = { children: [{ tagName: "parsererror", attributes: [], removeAttribute() {}, children: [] }] }; continue; }
      const attributes = [...given.matchAll(/([\w:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')/g)].map(([, name, one, two]) => ({ name, value: one ?? two }));
      const part = { tagName, attributes, children: [], inside: [], removeAttribute: (name) => { part.attributes = part.attributes.filter((each) => each.name !== name); } };
      open[0].children.push(part);
      open[0].inside.push(part);
      if (!alone) open.unshift(part);
    }
    return { documentElement: document.children[0] || open[0].children[0] };
  }
};
globalThis.XMLSerializer = class {
  serializeToString(part) {
    if (typeof part === "string") return part;
    const inside = part.inside.map((each) => this.serializeToString(each)).join("");
    const start = [part.tagName, ...part.attributes.map(({ name, value }) => `${name}="${value}"`)].join(" ");
    return inside ? `<${start}>${inside}</${part.tagName}>` : `<${start}/>`;
  }
};

const png = (more = "", type = "image/png") => new Blob([Buffer.from("\x89PNG\r\n\x1a\n" + more, "latin1")], { type });
const inUrl = (more, type = "image/png") => `data:${type};base64,` + Buffer.from("\x89PNG\r\n\x1a\n" + more, "latin1").toString("base64");
const inBody = (more) => inUrl(more).split(",")[1];

const AGENTS = {
  agents: [
    { id: "claude", name: "Claude Code", model: "opus", models: [
      { id: "opus", name: "Opus 5.5", efforts: ["low", "medium", "xhigh"], effort: "medium", fast: false },
      { id: "haiku", name: "Haiku 4.5", efforts: [] }] },
    { id: "codex", name: "Codex", models: [], error: "Not logged in" }],
  choice: { agent: "claude" },
};

// The tokens of a line as app.js has them.
const { codeLineTokens } = loadFunctions(["codeLineTokens", "extractTokenRanges", "mapTokenClass", "escapeHtml",
  "highlightStartLine", "highlightRequestTarget", "highlightQueryString", "highlightHeaderLine", "highlightHeaderValue", "highlightBodyLine",
  "highlightJsonLine", "highlightMarkupLine", "highlightMarkupToken", "highlightMarkupAttributes", "highlightMarkupPunctuation"]);
const codeLine = (...of) => [...codeLineTokens(...of)].map(({ cls, from, to }) => ({ cls, from, to }));

function fixture({ agents = AGENTS, refuse = {} } = {}) {
  const nodes = new Map(), calls = [], menus = [], picks = [], failures = [], app = {};
  const document = new Node();
  document.documentElement = new Node("html");
  document.getElementById = (id) => {
    assert.ok(html.includes(`id="${id}"`), `${id} is in the page`);
    if (!nodes.has(id)) nodes.set(id, new Node());
    return nodes.get(id);
  };
  document.createElement = (tag) => new Node(tag);
  document.createElementNS = (_, tag) => new Node(tag);
  document.createTextNode = (text) => Object.assign(new Node("#text"), { own: text });
  const get = document.getElementById;
  get("agentPanel").className = get("agentEnd").className = "hidden";
  get("agentLog").clientHeight = 400;
  get("agentText").placeholder = html.match(/id="agentText"[^>]* placeholder="([^"]+)"/)[1];
  get("agentLog").append(get("agentWorking"), get("agentUnread"), get("agentNext"));
  Object.assign(app, {
    document, pointedAt: null, tabs: {},
    async request(url, options) {
      const body = options && JSON.parse(options.body);
      calls.push(body ? [url, body] : url);
      const why = refuse[url];
      return { ok: !why, text: async () => why || "", blob: async () => png("kept"), json: async () => (url.startsWith("/api/agent/choice") ? { agent: body.agent, model: body.model, effort: body.effort, fast: body.fast, helpers: body.helpers } : agents) };
    },
    async save(tab) { calls.push(tab ? "save " + tab : "save"); },
    async copy(text) { if (refuse.copy) throw new Error(refuse.copy); calls.push("copy " + text); },
    fail: (error) => failures.push(error.message),
    openImage: async () => ({ width: 10, height: 10 }),
    showImage: (source, name, ...drawing) => calls.push(["show", name, source, ...drawing].join(" ")),
    showFile: (file) => app.files.push(file), files: [],
    size: (bytes) => bytes + " B",
    slideIn() {},
    trackMoves: () => () => {},
    stepsOpen: false,
    keepsSteps: () => app.stepsOpen,
    keepSteps: (open) => { app.stepsOpen = open; },
    menu: (anchor, sections) => menus.push(sections),
    pick: (anchor, programs, reread) => { picks.push(programs); app.reread = reread; },
    pointed: () => app.pointedAt,
    hasTraffic: () => !!app.traffic,
    openRecord: (id, byItself) => calls.push("record " + id + (byItself ? " by itself" : "")),
    openNumber: async (number) => { calls.push("number " + number); },
    openTab: (id, byItself) => calls.push("tab " + id + (byItself ? " by itself" : "")),
    openScreen: (name, sequence, byItself) => calls.push(["screen", name, sequence, byItself && "by itself"].filter(Boolean).join(" ")),
    changed: (screen) => calls.push("changed " + screen),
    tab: (id) => app.tabs[id] || null,
    signedInAs: async (id) => app.tabs[id].carries,
    code: { line: (...of) => (app.read.push(of), codeLine(...of)), mode: () => "json" }, read: [],
  });
  const controller = createController(app);
  controller.show("s1");
  const say = (items, more = {}) => controller.apply({ conversation: "c1", mode: "ask", working: true, items, ...more });
  const press = (label) => get("agentLog").all((node) => node.tag === "button" && node.textContent === label)[0].fire("click");
  const shown = () => get("agentLog").children.filter((node) => !node.classList.contains("hidden")).map((node) => node.textContent);
  const posts = () => calls.filter(Array.isArray);
  return { app, calls, posts, controller, failures, get, menus, picks, press, say, shown };
}
const card = (state = "waiting", more = {}) => ({ id: 9, kind: "ask", tab_id: "t1", method: "GET", url: "http://example.com/a", host: "example.com", state, ...more });

test("a change draws its line again, and another conversation clears the last", () => {
  const f = fixture();
  f.say([{ id: 1, kind: "you", text: "Hello", about: "#12 GET /a" }, { id: 2, kind: "agent", text: "Lo" }]);
  f.say([{ id: 2, kind: "agent", text: "Looking" }, { id: 3, kind: "step", text: "Read GET /a", record_id: "r1" }]);
  assert.deepEqual(f.shown(), ["#12 GET /aHello", "Looking", "Read GET /a", ""]);
  f.press("Read GET /a");
  assert.deepEqual(f.calls, ["record r1"]);
  f.say([{ id: 4, kind: "agent", text: "New" }], { conversation: "c2", working: false });
  assert.deepEqual(f.shown(), ["New"]);
});

test("the stream of a session starts again without lines twice", () => {
  const f = fixture();
  const all = [{ id: 1, kind: "you", text: "Hello" }, { id: 2, kind: "agent", text: "Hi" }];
  f.say(all);
  f.say(all);
  assert.deepEqual(f.shown().slice(0, 2), ["Hello", "Hi"]);
  assert.equal(f.shown().length, 3);
});

const title = (f) => f.shown()[0].match(/^Send this request to [^?]*\?/)[0];

test("a card says as whom the request on it goes, and not another one", async () => {
  const f = fixture();
  const tab = (text, carries) => { f.app.tabs.t1 = { text, carries, origin: "http://example.com" }; };
  const ask = () => f.say([card("waiting", { sign_in: "user B" })]);
  tab("GET /a HTTP/1.1\nCookie: s=B", "user B");
  ask();
  // Nothing that is not known yet.
  assert.equal(title(f), "Send this request to http://example.com?");
  await settle();
  assert.equal(title(f), "Send this request to http://example.com as user B?");
  // The person signs it in as somebody else, and looks at another session.
  tab("GET /a HTTP/1.1\nCookie: s=A", "user A");
  f.controller.tabsChanged();
  assert.equal(title(f), "Send this request to http://example.com?");
  await pause();
  assert.equal(title(f), "Send this request to http://example.com as user A?");
  f.controller.show("s2");
  f.controller.show("s1");
  ask();
  await settle();
  assert.equal(title(f), "Send this request to http://example.com as user A?");
  // Nobody is known, or the text is no request.
  tab("GET /a HTTP/1.1");
  f.controller.tabsChanged();
  await pause();
  assert.equal(title(f), "Send this request to http://example.com?");
  f.app.signedInAs = async () => { throw new Error("no request"); };
  tab("");
  f.controller.tabsChanged();
  await pause();
  assert.equal(title(f), "Send this request to http://example.com?");
  // A window that has not got the tab shows the address that was asked about.
  const other = fixture();
  other.say([card("waiting", { sign_in: "user B" })]);
  assert.equal(title(other), "Send this request to http://example.com as user B?");
});

test("a card asks once for a text, and takes no answer for the one before", async () => {
  const f = fixture(), asked = [];
  f.app.signedInAs = (id) => new Promise((answer) => asked.push([f.app.tabs[id].text, answer]));
  const type = (text) => { f.app.tabs.t1 = { text, origin: "http://example.com" }; f.controller.tabsChanged(); };
  f.app.tabs.t1 = { text: "1", origin: "http://example.com" };
  f.say([card("waiting", { sign_in: "user B" })]);
  await settle();
  for (const text of ["12", "123", "1234", "1234"]) type(text);
  await pause();
  assert.deepEqual(asked.map(([text]) => text), ["1", "1234"]);
  asked[1][1]("user A");
  asked[0][1]("user B");
  await settle();
  assert.equal(title(f), "Send this request to http://example.com as user A?");
});

const make = (tag, className, content) => {
  const node = new Node(tag);
  if (Array.isArray(content)) node.append(...content); else node.textContent = content || "";
  return node;
};

// The numbers the page shows for an answer, with what is inside an item in brackets.
function numbered(text) {
  const list = (node) => {
    let number = Number(node.attributes.start || 1);
    return node.children.map((item) => {
      const inner = item.children.filter((child) => ["ol", "ul"].includes(child.tag)).map(list);
      return (node.tag === "ol" ? number++ : "-") + (inner.length ? `(${inner.join(" ")})` : "");
    }).join(" ");
  };
  return prose(text, make).map((node) => (["ol", "ul"].includes(node.tag) ? list(node) : node.tag));
}

test("a numbered list keeps its numbers, whatever is inside and between its items", () => {
  assert.deepEqual(numbered("1. a\n   - b\n   - c\n   - d\n   - e\n2. f\n3. g\n4. h"), ["1(- - - -) 2 3 4"]);
  assert.deepEqual(numbered("1. a\n   1. b\n   2. c\n2. d\n   - e\n     1. f\n   - g\n   1. h\n\n3. i"), ["1(1 2) 2(-(1) - 1) 3"]);
  assert.deepEqual(numbered("- a\n  1. b\n  2. c\n- d"), ["-(1 2) -"]);
  assert.deepEqual(numbered("3. a\n4. b"), ["3 4"]);
  assert.deepEqual(numbered("1. a\n\nBetween.\n\n2. b\n   ```\n   c\n   ```\n3. d\n4. e"), ["1", "p", "2", "pre", "3 4"]);
});

test("a block of code in an item is without the item's indent, and ends where it ends", () => {
  const code = (text) => prose(text, make).filter((node) => node.tag === "pre").map((node) => node.textContent);
  assert.deepEqual(code("1. a\n   ```http\n   GET / HTTP/1.1\n     b\n\n   c\n   ```\n2. d"), ["GET / HTTP/1.1\n  b\n\nc"]);
  assert.deepEqual(code("1. ```\n   GET / HTTP/1.1\n   ```\n2. d"), ["GET / HTTP/1.1"]);
  assert.deepEqual(numbered("1. ```\n   GET / HTTP/1.1\n   ```\n2. d"), ["1", "pre", "2"]);
});

test("a cell can hold a bar, and code, bold and numbers need no space around them", () => {
  const drawn = (text) => {
    const nodes = prose(text, make, { number: (part) => make("number", "", part) });
    return nodes.flatMap((node) => node.all((each) => ["td", "code", "strong", "number"].includes(each.tag)))
      .map((node) => `${node.tag} ${node.textContent}`);
  };
  assert.deepEqual(drawn("| a | b |\n|---|---|\n| `x \\| y` | #12 |"), ["td x | y", "code x | y", "td #12", "number #12"]);
  assert.deepEqual(drawn("`/orders`에서 **`a`와 `*.example.com`**을 #123은 (#124)"),
    ["code /orders", "strong a와 *.example.com", "code a", "code *.example.com", "number #123", "number #124"]);
});

test("nothing the agent writes becomes markup, a link or a picture", () => {
  const text = "<img src=x onerror=alert(1)> [here](http://example.com/?leak) ![](http://example.com/p.png)\n\n# Found\n- **`/orders`** is open\n  - for all\n1. one\n\n| a | b |\n|---|---|\n| 1 | <b>2</b> |\n```\n<script>\n```\nend";
  const blocks = prose(text, make);
  assert.deepEqual(blocks.map((node) => node.tag), ["p", "p", "ul", "ol", "div", "pre", "p"]);
  assert.equal(blocks[0].textContent, text.split("\n")[0]);
  assert.equal(blocks[2].textContent, "/orders is openfor all");
  assert.equal(blocks[4].textContent, "ab1<b>2</b>");
  assert.equal(blocks[5].textContent, "<script>");
  const tags = new Set(blocks.flatMap((node) => node.all(() => true)).map((node) => node.tag));
  for (const tag of ["a", "img", "script", "b"]) assert.ok(!tags.has(tag), tag);
  // An answer is drawn while it is written, so every beginning of it is drawn.
  for (let end = 0; end <= text.length; end += 1) prose(text.slice(0, end), make);
});

test("an answer is read in the time its length takes, whatever it repeats", () => {
  const start = performance.now();
  const took = (tags, text) => {
    assert.deepEqual(prose(text, make).map((node) => node.tag), tags);
    // One of these held the window for minutes.
    assert.ok(performance.now() - start < 30_000, `${performance.now() - start} ms`);
  };
  took(["p"], "![".repeat(50_000));
  took(["p"], `|a\n${" ".repeat(5_000)}${"-".repeat(5_000)}x`);
  took(["ul"], `- ${" ".repeat(200_000)}${"a".repeat(200_000)}\rb`);
});

test("a list and a table are read in a file with the line ends of Windows", () => {
  assert.deepEqual(numbered("1. a\r\n2. b\r\n\r\nc\r\n\r\n| a |\r\n| - |\r\n| b |\r\n"), ["1 2", "p", "div"]);
});

// Each line of a block with what is coloured in it.
const coloured = (f) => f.get("agentLog").all((node) => node.tag === "pre").map((pre) => pre.children
  .map((line) => line.children.map((part) => (part.tag === "span" ? `<${part.className.replace("token-", "")} ${part.textContent}>` : part.textContent)).join("")).join(""));

test("code has the colours of its language, and stays the text it is", () => {
  for (const [word, name, text, shown] of [
    ["bash", "Bash", "# don't\nfor i in 1; do curl -X POST \"http://example.com/#$i\" --data '{\n\"a\": 1}'; done\necho a#b",
      "<version # don't>\n<js-keyword for> i <js-keyword in> <json-number 1>; <js-keyword do> curl <method -X> POST <js-string \"http://example.com/#><url $i><js-string \"> <method --data> <js-string '{>"
      + "\n<js-string \"a\": 1}'>; <js-keyword done>\necho a#b"],
    ["py", "Python", "def a():\n  \"\"\"It's\n  long\"\"\"\n  return None # x", "<js-keyword def> a():\n  <js-string \"\"\"It's>\n<js-string   long\"\"\">\n  <js-keyword return> <js-keyword None> <version # x>"],
    ["yaml", "YAML", "a: it's\n- url: http://example.com/#a # b", "<json-key a>: it's\n- <json-key url>: http://example.com/#a <version # b>"],
    ["sql", "SQL", "select 'a' /* b\nc */ from t", "<js-keyword select> <js-string 'a'> <version /* b>\n<version c */> <js-keyword from> t"],
    ["rust", "Rust", "fn a<'b>() { 'c' }", "<js-keyword fn> a<'b>() { <js-string 'c'> }"],
    ["go", "Go", "s := `a\nb` // c", "s := <js-string `a>\n<js-string b`> <version // c>"],
    ["java", "Java", "return a1; // b", "<js-keyword return> a1; <version // b>"],
    ["php", "PHP", "echo $a; # b", "<js-keyword echo> <url $a>; <version # b>"],
    ["ruby", "Ruby", "@a = nil", "<url @a> = <js-keyword nil>"],
    ["diff", "Diff", "--- a\n@@ -1 @@\n-b\n+c\n d", "<version --- a>\n<url @@ -1 @@>\n<cookie-name -b>\n<method +c>\n d"],
    ["json", "JSON", "{\n  \"a\": 1\n}", "{\n  <json-key \"a\"><punctuation :> <json-number 1>\n}"],
    ["http", "HTTP", "GET /a?b=1 HTTP/1.1\nContent-Type: application/json\n\n{\"a\": true}",
      "<method GET> <target /a><punctuation ?><query-key b><punctuation =><query-value 1> <version HTTP/1.1>\n<header Content-Type><punctuation :> <plain application/json>\n\n{<json-key \"a\"><punctuation :> <json-boolean true>}"],
    ["html", "HTML", "<img src=x onerror=alert(1)>", null],
    ["nothing", null, "for <b> in 1", "for <b> in 1"],
  ]) {
    const f = fixture();
    f.say([{ id: 1, kind: "agent", text: "```" + word + "\n" + text + "\n```" }]);
    const [pre] = f.get("agentLog").all((node) => node.tag === "pre");
    assert.equal(pre.textContent, text + "\n");
    if (shown) assert.equal(coloured(f)[0], shown + "\n");
    const [head] = f.get("agentLog").all((node) => node.className === "agent-code-name");
    assert.equal(head?.textContent ?? null, name);
    assert.ok(!f.get("agentLog").all((node) => ["img", "b"].includes(node.tag)).length);
  }
});

test("a token never loses or doubles a letter", () => {
  const parts = ["'", '"', "`", "\\", "#", "$", "/*", "*/", '"""', "--", "//", "a", "for", "1", " ", ":", "-x", "@", "{", "}", "+", "\n"];
  let next = 7;
  const any = () => parts[(next = (next * 48271) % 2147483647) % parts.length];
  for (const word of ["bash", "yaml", "sql", "py", "ruby", "php", "go", "rust", "java", "c", "diff", "a.ts"]) {
    const { read } = word === "a.ts" ? fileLanguage(word) : codeLanguage(word, {});
    for (let round = 0; round < 200; round += 1) {
      let open;
      for (const line of Array.from({ length: 30 }, any).join("").split("\n")) {
        const got = read(line, open);
        let at = 0;
        for (const { from, to } of got.tokens) {
          assert.ok(from >= at && to > from && to <= line.length, `${word}: ${line}`);
          at = to;
        }
        ({ open } = got);
      }
    }
  }
});

test("a block that is being written keeps its lines, and reads the last one alone again", () => {
  const f = fixture(), rows = Array.from({ length: 40 }, (_, at) => `  "field ${at}": ${at},`);
  const says = (text) => f.say([{ id: 1, kind: "agent", text: "Look:\n```json\n" + text }]);
  const block = () => f.get("agentLog").all((node) => node.tag === "pre")[0];
  // Half a word can be the name of another language.
  f.say([{ id: 1, kind: "agent", text: "Look:\n```js" }]);
  assert.deepEqual(f.get("agentLog").all((node) => node.className === "agent-code-name"), []);
  says(rows.join("\n"));
  const pre = block(), lines = [...pre.children];
  assert.equal(f.app.read.length, 40);
  f.app.read = [];
  says(rows.join("\n") + ' "more"');
  assert.equal(block(), pre);
  assert.deepEqual(pre.children.slice(0, 39), lines.slice(0, 39));
  assert.deepEqual(f.app.read, [[rows[39] + ' "more"', "json"]]);
  // The end of the block comes one letter after the other.
  for (const end of ["\n`", "\n``", "\n```", "\n```\nDone"]) says(rows.join("\n") + end);
  assert.equal(block(), pre);
  assert.equal(pre.textContent, rows.join("\n") + "\n");
  assert.deepEqual(pre.children.slice(0, 39), lines.slice(0, 39));
});

test("a number the agent names opens that request, and a block of code can be copied", async () => {
  const f = fixture();
  f.say([{ id: 1, kind: "agent", text: "Compare **#12** with (#7), not a#3, http://example.com/#4 or `#5`.\n\n```\ncurl http://example.com\n```" }]);
  const links = f.get("agentLog").all((node) => node.className === "agent-number");
  assert.deepEqual(links.map((node) => node.textContent), ["#12", "#7"]);
  links[1].fire("click");
  f.get("agentLog").all((node) => node.className === "agent-copy")[0].fire("click");
  await settle();
  assert.deepEqual(f.calls, ["number 7", "copy curl http://example.com"]);
});

const SVG = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><text>alert("#1")</text></svg>';
const seen = (f, tag) => f.get("agentLog").all((node) => !node.classList.contains("hidden")).filter((node) => node.tag === tag
  && !f.get("agentLog").all((each) => each.classList.contains("hidden")).some((each) => each.all((inner) => inner === node).length));

test("a drawing is code until it is whole and shows, and is an image then", () => {
  const f = fixture();
  const says = (text) => f.say([{ id: 1, kind: "agent", text }]);
  says("The flow:\n```svg\n" + SVG);
  assert.equal(f.get("agentLog").all((node) => node.tag === "img").length, 0, "it is still being written");
  assert.deepEqual(seen(f, "pre").map((node) => node.textContent), [SVG + "\n"]);
  says("The flow:\n```svg\n" + SVG + "\n```");
  const [image] = f.get("agentLog").all((node) => node.tag === "img");
  assert.equal(image.src, "data:image/svg+xml;charset=utf-8," + encodeURIComponent(SVG));
  assert.deepEqual([seen(f, "pre").length, seen(f, "img").length], [1, 0], "it may be no drawing");
  image.fire("load");
  assert.deepEqual([seen(f, "pre").length, seen(f, "img").length], [0, 1]);
  // It does not go back to code with each word that follows.
  says("The flow:\n```svg\n" + SVG + "\n```\nThat");
  assert.deepEqual(seen(f, "img"), [image]);
  image.parent.fire("click");
  assert.deepEqual(f.calls, [`show Drawing ${image.src} ${SVG}`]);
  // Nothing of it is in the page but the source of the image.
  assert.ok(!f.get("agentLog").all((node) => ["svg", "script"].includes(node.tag)).length);
});

test("a drawing that is written as it stands in a page shows too", () => {
  const f = fixture();
  const source = (text) => {
    f.say([{ id: 1, kind: "agent", text: "```SVG\n" + text + "\n```" }]);
    return decodeURIComponent(f.get("agentLog").all((node) => node.tag === "img")[0].src.split(",")[1]);
  };
  assert.equal(source('<svg viewBox="0 0 1 1"/>'), '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>');
  assert.equal(source("<svg/>"), '<svg xmlns="http://www.w3.org/2000/svg"/>');
});

// Ten of the last one in each: a few lines that show 10^levels parts.
const nested = (levels, one, all) => Array.from({ length: levels }, (_, at) => one(at + 1, at)).join("") + all(levels);
const inDrawing = (inside) => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 300">${inside}</svg>`;

test("a drawing that could multiply itself stays code", () => {
  const uses = nested(6, (id, last) => `<g id="a${id}">${`<use href="#a${last}"/>`.repeat(10)}</g>`, (id) => `<use href="#a${id}"/>`);
  const marked = (name) => (id, last) => `<marker id="m${id}"><path d="M0 0h1v1h1" ${name}="url(#m${last})"/></marker>`;
  const line = (name) => (id) => `<path d="M0 0h9" ${name}="url(#m${id})"/>`;
  const more = {
    use: uses,
    "a name of its own for use": uses.replaceAll("<use", "<s:use").replace("<g ", '<g xmlns:s="http://www.w3.org/2000/svg" '),
    "a drawing in a drawing": `<image href="data:image/svg+xml;base64,${Buffer.from(inDrawing(uses)).toString("base64")}"/>`,
    "a page in a drawing": '<foreignObject width="9" height="9"><p>a</p></foreignObject>',
    markers: nested(6, marked("marker-start"), line("marker-start")),
    "markers in the middle": nested(6, marked("marker-mid"), line("marker-mid")),
    // The lines of a marker have what is given around it.
    "markers by what is around them": '<g marker-end="url(#m2)"><marker id="m1"><path d="M0 0h9"/></marker><marker id="m2"><path d="M0 0h9"/></marker></g>',
    "a marker that names one": '<marker id="m1" marker-end="url(#m2)"><path d="M0 0h9"/></marker>',
    patterns: nested(6, (id, last) => `<pattern id="p${id}"><rect fill="url(#p${last})"/></pattern>`, (id) => `<rect fill="url(#p${id})"/>`),
    masks: '<mask id="m"><rect mask="url(#m)"/></mask>',
    filters: '<filter id="f"><feTile/></filter><rect filter="url(#f)"/>',
    motion: '<rect><animate attributeName="x" to="9" dur="1s" repeatCount="indefinite"/></rect>',
    "a sheet of styles": "<style>path { marker-mid: url(#m) }</style>",
    "a style": '<path style="marker-mid: url(#m)"/>',
    script: "<script>alert(1)</script>",
    "a script at an event": '<rect onload="alert(1)"/>',
    "a link": '<rect href="http://example.com/"/>',
    "another host": '<rect fill="url(http://example.com/a.svg#a)"/>',
    "another host in other letters": '<rect fill="\\75rl(http://example.com/a.svg#a)"/>',
    "too many parts": "<g/>".repeat(1000),
    "too deep": "<g>".repeat(16) + "</g>".repeat(16),
    "too long": " ".repeat(30000),
  };
  const entities = '<!DOCTYPE svg [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;">]>' + inDrawing("<text>&b;</text>");
  const f = fixture();
  f.say([{ id: 1, kind: "agent", text: "```svg\n" + inDrawing(uses) + "\n```\n```svg\n" + entities + "\n```" }]);
  assert.equal(f.get("agentLog").all((node) => node.tag === "img").length, 0);
  assert.deepEqual(seen(f, "pre").map((node) => node.textContent), [inDrawing(uses), entities].map((text) => text + "\n"));

  assert.equal(drawable(entities), null);
  for (const [name, inside] of Object.entries(more)) assert.equal(drawable(inDrawing(inside)), null, name);
});

test("a drawing with arrows, gradients and any words shows, its lines without dashes", () => {
  const flow = (dashes) => inDrawing('<title>Sign-in</title><defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">'
    + '<path d="M0 0L10 5L0 10z" fill="#345"/></marker><linearGradient id="sky"><stop offset="0" stop-color="#fff"/></linearGradient></defs>'
    + '<g fill="none" stroke="#345" stroke-width="1.5"><rect x="20" y="20" width="100" height="36" rx="6" fill="url(#sky)"/>'
    + `<path d="M70 90h280"${dashes} marker-end="url(#arrow)"/></g><text x="30" y="40" font-size="13">Response data: url(x)</text>`);
  assert.equal(drawable(flow(' stroke-dasharray="4 3"')), flow(""));
  // What is before the drawing is not shown, so a sheet of styles there is none.
  assert.equal(drawable('<?xml version="1.0"?>\n' + flow("")), flow(""));
});

test("other code stays code, and what comes after a drawing keeps the log at its end", () => {
  const f = fixture();
  f.say([{ id: 1, kind: "agent", text: "```xml\n<svg/>\n```\n```svg-like\n<svg/>\n```\n```\n<svg/>\n```" }]);
  assert.equal(f.get("agentLog").all((node) => node.tag === "img").length, 0);
  assert.equal(seen(f, "pre").length, 3);
  const log = f.get("agentLog");
  for (const [top, then] of [[600, 1500], [0, 0]]) {
    f.say([{ id: 2, kind: "agent", text: "```svg\n<svg width='" + top + "'/>\n```" }]);
    Object.assign(log, { scrollHeight: 1000, scrollTop: top });
    const [image] = log.all((node) => node.tag === "img");
    // It is larger than its code was.
    const { toggle } = image.parent.classList;
    image.parent.classList.toggle = (...change) => { toggle(...change); log.scrollHeight = 1500; };
    image.fire("load");
    assert.equal(log.scrollTop, then);
  }
});

test("a picture of History is shown by its number, and one at any other address stays text", () => {
  const f = fixture();
  const others = "![a](http://example.com/p.png) ![b](data:image/png;base64,AAAA) ![c](/api/agent) ![d](#12/../3) ![e](#x) [f](#12)";
  const text = "**Here: ![The *logo*](#12)**, ![](#12) " + others;
  f.say([{ id: 1, kind: "agent", text }]);
  const [first, second, ...more] = f.get("agentLog").all((node) => node.tag === "img");
  assert.deepEqual([first, second].map((image) => image.src), Array(2).fill("/api/agent/captured/12?session_id=s1"));
  assert.equal(more.length, 0);
  assert.equal(f.shown()[0], text.replaceAll("**", ""), "until it is read, and when it is no picture");
  first.fire("load");
  assert.deepEqual(seen(f, "img"), [first]);
  first.parent.fire("click");
  assert.deepEqual(f.calls, ["show The *logo* /api/agent/captured/12?session_id=s1"]);
  f.say([{ id: 1, kind: "agent", text: text + " more" }]);
  assert.deepEqual(seen(f, "img"), [first], "and with the words that follow");
});

test("however many images are read in a frame, the log is laid out once for them", (t) => {
  const f = fixture(), log = f.get("agentLog"), frames = [];
  t.mock.method(globalThis, "requestAnimationFrame", (run) => frames.push(run));
  f.say([{ id: 1, kind: "agent", text: "![a](#1) ![b](#2) ![c](#3)" }]);
  let read = 0;
  Object.defineProperty(log, "scrollHeight", { get: () => { read += 1; return 1000; } });
  log.scrollTop = 600;
  const images = log.all((node) => node.tag === "img");
  for (const image of images) image.fire("load");
  assert.deepEqual([frames.length, read, seen(f, "img").length], [1, 0, 0]);
  frames.shift()();
  assert.deepEqual(seen(f, "img"), images);
  assert.ok(read <= 4, `${read} times`);
  // One that comes later has a frame of its own.
  images[0].fire("load");
  assert.equal(frames.length, 1);
});

test("a card shows the tab as it is now, and Send saves it first", async () => {
  const f = fixture();
  f.say([card()]);
  assert.match(f.shown()[0], /^Send this request to http:\/\/example\.com\?GET http:\/\/example\.com\/a/);
  f.app.tabs.t1 = { text: "GET /b HTTP/1.1\nHost: example.com", origin: "http://example.com:8080" };
  f.controller.tabsChanged();
  assert.match(f.shown()[0], /^Send this request to http:\/\/example\.com:8080\?GET \/b HTTP\/1\.1/);
  f.press("Edit");
  f.press("Send");
  await settle();
  assert.deepEqual(f.calls, ["tab t1", "save t1", ["/api/agent/answer", { session_id: "s1", item: 9, answer: "send" }]]);
  f.say([card("sent"), { id: 10, kind: "step", text: "Sent GET /b 200", record_id: "r1", tab_id: "t1" }]);
  // Nothing of the card is left; the last line is "Working…", which has no text here.
  assert.deepEqual(f.shown(), ["Sent GET /b 200", ""]);
});

test("Send says which request the card showed", async () => {
  const f = fixture(), shown = { request_text: "GET /b HTTP/1.1", target_scheme: "http", target_host: "example.com", target_port: "80" };
  f.app.tabs.t1 = { text: "GET /b HTTP/1.1", origin: "http://example.com", shown };
  f.say([card()]);
  f.press("Send");
  await settle();
  assert.deepEqual(f.calls, ["save t1", ["/api/agent/answer", { session_id: "s1", item: 9, answer: "send", shown }]]);
});

test("a card says how much of a long request it leaves out", () => {
  const f = fixture();
  f.app.tabs.t1 = { text: "GET /b HTTP/1.1\n\n" + "a".repeat(9000), origin: "http://example.com" };
  f.say([card()]);
  assert.match(f.shown()[0], /a\n… 3,017 more characters in ReplayDon't/);
  f.app.tabs.t1 = { text: "GET /b HTTP/1.1", origin: "http://example.com" };
  f.controller.tabsChanged();
  assert.doesNotMatch(f.shown()[0], /more characters/);
});

test("a card says that a body can hold a second request, and shows all of it", () => {
  const f = fixture();
  f.app.tabs.t1 = { text: "GET /a HTTP/1.1\nTransfer-Encoding: chunked\n\n0\n\n" + "a".repeat(9000) + "end", origin: "http://example.com" };
  f.say([card("waiting", { holds_another: true })]);
  assert.match(f.shown()[0], /^Send this request to http:\/\/example\.com\?Its body can hold a second request\. Read it to the end\.GET [^]*aend/);
  // Each of them is looked at.
  assert.doesNotMatch(f.shown()[0], /more characters|Don't ask again/);
});

test("a card can stop asking for reads, and Skip sends nothing", async () => {
  const f = fixture();
  f.say([card()]);
  const box = f.get("agentLog").all((node) => node.type === "checkbox")[0];
  box.checked = true;
  box.fire("change");
  // The tab changes under it, and the card is drawn again.
  f.app.tabs.t1 = { text: "GET /b HTTP/1.1", origin: "http://example.com" };
  f.controller.tabsChanged();
  assert.equal(f.get("agentLog").all((node) => node.type === "checkbox")[0].checked, true);
  f.press("Send");
  await settle();
  assert.equal(f.posts()[0][1].answer, "send_and_stop_asking");

  const post = fixture();
  post.say([card("waiting", { method: "POST" })]);
  assert.equal(post.get("agentLog").all((node) => node.type === "checkbox").length, 0);
  post.press("Skip");
  await settle();
  assert.deepEqual(post.calls, [["/api/agent/answer", { session_id: "s1", item: 9, answer: "skip" }]]);
  post.say([card("skipped", { method: "POST" })]);
  assert.equal(post.shown()[0], "Skipped POST http://example.com/a");
});

test("with nothing typed, Enter answers a card that waits and Escape skips it", async (t) => {
  t.mock.timers.enable({ apis: ["Date"] });
  const f = fixture(), text = f.get("agentText");
  const key = async (key, more) => { const event = text.fire("keydown", { key, ...more }); await settle(); return event; };
  const answers = () => f.posts().map(([url, body]) => [url.replace("/api/agent/", ""), body.answer].filter(Boolean).join(" "));
  f.say([card()]);
  await key("Enter");
  assert.deepEqual(answers(), [], "it came while the person was typing");
  t.mock.timers.tick(600);
  for (const more of [{ repeat: true }, { isComposing: true }, { keyCode: 229 }]) {
    await key("Enter", more);
    await key("Escape", more);
  }
  assert.deepEqual(answers(), []);
  assert.ok((await key("Enter")).prevented);
  assert.deepEqual(answers(), ["answer send"]);

  // The next card is another matter, and so is one whose request changed.
  f.say([card("sent"), card("waiting", { id: 10, tab_id: "t2" })]);
  await key("Enter");
  t.mock.timers.tick(600);
  f.app.tabs.t2 = { text: "DELETE /b HTTP/1.1", origin: "http://example.com" };
  f.controller.tabsChanged();
  await key("Enter");
  assert.equal(answers().length, 1);
  await key("Escape");
  await key("Escape");
  assert.deepEqual(answers().slice(1), ["answer skip"], "and not the whole run");
  assert.equal(f.posts().at(-1)[1].item, 10);
  f.say([card("skipped", { id: 10 })]);
  await key("Escape", { repeat: true });
  assert.equal(answers().length, 2);
  await key("Escape");
  assert.deepEqual(answers().slice(2), ["stop"]);
});

test("one Escape skips the card or closes a list's details, by where the focus is", async () => {
  const f = fixture(), text = f.get("agentText"), list = new Node();
  let closed = 0;
  const { onDetailEscape } = loadFunctions(["onDetailEscape", "isEditableTarget"], {
    HTMLElement: Node, getActiveModalAction: () => null,
    document: { querySelectorAll: (selector) => selector === "[data-detail-close]" ? [{ getClientRects: () => [{}], click: () => { closed += 1; } }] : [] },
  });
  assert.match(html, /<textarea [^>]*id="agentText"/);
  Object.assign(text, { tagName: "TEXTAREA" });
  Object.assign(list, { tagName: "DIV", closest: () => null });
  // As the page has them: the document hears it first, then what has the focus.
  const escape = async (target) => {
    let prevented = false;
    onDetailEscape({ key: "Escape", target, preventDefault() { prevented = true; } });
    target.fire("keydown", { key: "Escape" });
    await settle();
    return prevented;
  };
  f.say([card()]);
  assert.equal(await escape(list), true);
  assert.deepEqual([closed, f.posts()], [1, []], "the card waits on");
  assert.equal(await escape(text), false);
  assert.deepEqual([closed, f.posts().map(([, body]) => body.answer)], [1, ["skip"]], "the details stay");
});

test("Enter answers a card as its button does, and with something typed the keys are the field's", async (t) => {
  t.mock.timers.enable({ apis: ["Date"] });
  const f = fixture(), text = f.get("agentText");
  f.say([card()]);
  t.mock.timers.tick(600);
  const box = f.get("agentLog").all((node) => node.type === "checkbox")[0];
  box.checked = true;
  box.fire("change");
  text.value = "No, the other one";
  text.fire("keydown", { key: "Enter" });
  await settle();
  text.value = "Wait";
  text.fire("keydown", { key: "Escape" });
  await settle();
  text.value = "";
  text.fire("keydown", { key: "Enter" });
  await settle();
  assert.deepEqual(f.posts().map(([url, body]) => [url, body.text || body.answer]), [
    ["/api/agent/message", "No, the other one"], ["/api/agent/stop", undefined], ["/api/agent/answer", "send_and_stop_asking"]]);
});

test("the field says that another word is an answer to a card too", () => {
  const f = fixture(), text = f.get("agentText");
  f.say([card()]);
  assert.equal(text.placeholder, "Say what to do instead");
  f.say([card("skipped")]);
  assert.equal(text.placeholder, "Ask about this session");
  f.say([card("waiting", { id: 10 })]);
  f.controller.show("s2");
  assert.equal(text.placeholder, "Ask about this session");
});

test("who has scrolled up gets a button to the end, or to the card that waits", async (t) => {
  t.mock.timers.enable({ apis: ["Date"] });
  const f = fixture(), log = f.get("agentLog"), end = f.get("agentEnd"), text = f.get("agentText");
  const shown = () => (end.classList.contains("hidden") ? null : end.textContent || end.attributes["aria-label"]);
  Object.assign(log, { clientHeight: 400, scrollHeight: 1000, scrollTop: 600 });
  f.say([{ id: 1, kind: "agent", text: "Hi" }]);
  assert.equal(shown(), null, "at the end already");
  log.scrollTop = 100;
  log.fire("scroll");
  assert.equal(shown(), "Go to the end");
  end.fire("click");
  assert.deepEqual([log.scrollTop, shown(), Node.focused], [1000, null, text]);

  log.scrollTop = 100;
  f.say([card()]);
  assert.deepEqual([shown(), log.scrollTop], ["Waiting for you", 100], "and what is being read stays");
  const node = log.children.find((child) => child.classList.contains("agent-card"));
  node.at = 800;
  // Enter shows the request first, and sends it once it was in view.
  t.mock.timers.tick(600);
  text.fire("keydown", { key: "Enter" });
  await settle();
  assert.deepEqual([f.posts(), log.scrollTop], [[], 784]);
  text.fire("keydown", { key: "Enter" });
  await settle();
  assert.deepEqual(f.posts(), [], "nor by a second press before it is read");
  log.scrollTop = 100;
  end.fire("click");
  assert.equal(log.scrollTop, 784);
  t.mock.timers.tick(600);
  text.fire("keydown", { key: "Enter" });
  await settle();
  assert.equal(f.posts().length, 1);

  f.controller.show("s2");
  Object.assign(log, { scrollHeight: 400, scrollTop: 0 });
  f.say([]);
  assert.equal(shown(), null);
});

test("the request that comes over the field does not take the last line out of view", async () => {
  const f = fixture(), log = f.get("agentLog"), about = f.get("agentAbout");
  f.get("agentToggle").fire("click");
  Object.assign(log, { scrollHeight: 1000, scrollTop: 600 });
  // The log gives its height to the line.
  const { toggle } = about.classList;
  about.classList.toggle = (...change) => { toggle(...change); log.clientHeight = about.classList.contains("hidden") ? 400 : 372; };
  f.app.pointedAt = { key: "r1", label: "#12 GET /a", request: 12 };
  const look = async () => { f.app.document.fire("click"); await settle(); };
  await look();
  assert.equal(log.scrollTop, 1000);
  f.app.pointedAt = null;
  await look();
  f.app.pointedAt = { key: "r1", label: "#12 GET /a", request: 12 };
  log.scrollTop = 100;
  await look();
  assert.equal(log.scrollTop, 100, "who has scrolled up reads on");
});

test("a change is asked about with what it does, and is let through or not", async () => {
  const change = (state = "waiting", more = {}) => ({ id: 9, kind: "allow", title: "Change Scope?", detail: "+ example.com\n", button: "Apply", state, ...more });
  const f = fixture();
  f.say([change()]);
  assert.equal(f.shown()[0], "Change Scope?+ example.comApplySkip");
  assert.ok(f.get("agentToggle").classList.contains("is-waiting"));
  f.press("Apply");
  await settle();
  assert.deepEqual(f.calls, [["/api/agent/answer", { session_id: "s1", item: 9, answer: "send" }]]);
  f.say([change("skipped")]);
  assert.equal(f.shown()[0], "Skipped: Change Scope");
  f.say([change("ended")]);
  assert.equal(f.shown()[0], "Not done: Change Scope");

  const again = fixture();
  again.say([change("waiting", { title: "Turn Intercept on?", detail: "", button: "Turn on", again: "Intercept" })]);
  assert.equal(again.shown()[0], "Turn Intercept on?Don't ask again about InterceptTurn onSkip");
  const box = again.get("agentLog").all((node) => node.type === "checkbox")[0];
  box.checked = true;
  box.fire("change");
  again.press("Turn on");
  await settle();
  assert.equal(again.posts()[0][1].answer, "send_and_stop_asking");
});

test("the window goes where the agent takes it, once, and reads what it changed", () => {
  const f = fixture();
  const step = (id, more) => ({ id, kind: "step", text: "Step " + id, ...more });
  const before = [step(1, { screen: "scope", show: true }), step(2, { screen: "replace" })];
  f.say(before);
  assert.deepEqual(f.calls, [], "what was done before moves nothing");
  f.say([...before, step(3, { screen: "scope" }), step(4, { screen: "map", show: true }), step(5, { record_id: "r1", show: true }), step(6, { tab_id: "t1", show: true }), step(7, { record_id: "r2" })]);
  assert.deepEqual(f.calls, ["changed scope", "screen map by itself", "record r1 by itself", "tab t1 by itself"]);
  f.say([step(4, { screen: "map", show: true })]);
  assert.equal(f.calls.length, 4);
  f.press("Step 3");
  assert.equal(f.calls.at(-1), "screen scope");
  f.say([step(8, { screen: "sequence", item_id: "q1" })]);
  assert.equal(f.calls.at(-1), "changed sequence");
  f.press("Step 8");
  assert.equal(f.calls.at(-1), "screen sequence q1");
});

test("the results of the attack the agent ran open, and those on screen are not read again", async () => {
  const calls = [], state = { fuzzerAttackRecordId: "a1" }, workflow = {};
  const { openAgentAttack } = loadFunctions(["openAgentAttack"], {
    state,
    refreshFuzzerSavedRuns: async () => { calls.push("list"); workflow.selectedRunId = ""; },
    fuzzerResultsWorkflowState: () => workflow,
    readFuzzerSavedRun: async (how) => calls.push(how + " " + workflow.selectedRunId),
  });
  await openAgentAttack("a1");
  await openAgentAttack("a2");
  assert.deepEqual(calls, ["list", "view a2"]);
});

test("a sequence the agent has just saved is read and then selected", async () => {
  const calls = [], state = { sequenceDefinitions: [] };
  const { openAgentSequence } = loadFunctions(["openAgentSequence"], {
    state,
    refreshSequences: async () => { calls.push("read"); state.sequenceDefinitions = [{ id: "q1" }]; },
    selectSequence: async (id) => calls.push(id),
    showToast: (text) => calls.push(text),
  });
  await openAgentSequence("q1");
  await openAgentSequence("q1");
  await openAgentSequence("gone");
  assert.deepEqual(calls, ["read", "q1", "q1", "read", "This sequence is deleted."]);
});

test("what is written while it works goes at once, and is dim until the agent comes to it", async () => {
  const f = fixture(), text = f.get("agentText");
  f.say([{ id: 1, kind: "you", text: "Look" }]);
  f.app.pointedAt = { key: "r1", label: "#12 GET /a", request: 12 };
  f.get("agentToggle").fire("click");
  text.value = "And then this";
  text.fire("keydown", { key: "Enter" });
  await settle();
  assert.deepEqual(f.posts(), [["/api/agent/message", { session_id: "s1", text: "And then this", about: { label: "#12 GET /a", request: 12 } }]]);
  assert.equal(text.value, "");

  const words = { text: "And then this", about: "#12 GET /a" };
  f.say([{ id: 2, kind: "step", text: "Read GET /a" }], { unread: [words] });
  assert.deepEqual(f.shown(), ["Look", "Read GET /a", "", "#12 GET /aAnd then this"]);
  f.say([{ id: 3, kind: "you", ...words }]);
  assert.deepEqual(f.shown(), ["Look", "Read GET /a", "#12 GET /aAnd then this", ""]);
  text.fire("keydown", { key: "Escape" });
  await settle();
  assert.deepEqual(f.posts().at(-1), ["/api/agent/stop", { session_id: "s1" }]);
});

test("the button is Send while something is typed, also as the agent works", async () => {
  const f = fixture(), text = f.get("agentText"), send = f.get("agentSend");
  f.say([]);
  assert.equal(send.title, "Stop");
  text.value = "No, the other one";
  text.fire("input");
  assert.deepEqual([send.title, send.classList.contains("is-stop")], ["Send", false]);
  f.get("agentForm").fire("submit");
  await settle();
  assert.deepEqual(f.posts(), [["/api/agent/message", { session_id: "s1", text: "No, the other one" }]]);
  assert.equal(send.title, "Stop");
});

test("what a session's agent did not come to is not shown in another", () => {
  const f = fixture();
  f.say([], { unread: [{ text: "And then this" }] });
  f.controller.show("s2");
  assert.equal(f.get("agentUnread").textContent, "");
});

test("Ask agent opens the panel beside what it is about", () => {
  const f = fixture();
  f.app.pointedAt = { key: "r1", label: "#12 GET /a", request: 12 };
  f.controller.ask();
  assert.ok(!f.get("agentPanel").classList.contains("hidden"));
  assert.equal(f.get("agentAboutLabel").textContent, "#12 GET /a");
  f.get("agentAboutRemove").fire("click");
  f.controller.ask();
  assert.equal(f.get("agentAboutLabel").textContent, "#12 GET /a");
});

test("every screen the agent can name is one of the window's", () => {
  const rust = fs.readFileSync(path.join(__dirname, "../src/bin/sniper-cli/actions.rs"), "utf8");
  const names = Array.from(rust.match(/const SCREENS[^]*?\];/)[0].matchAll(/\("([a-z-]+)", "/g), (found) => found[1]);
  assert.equal(names.length, 19);
  const tab = (key, name, calls) => ({ dataset: { [key]: name }, click: () => calls.push(name) });
  const tabs = (key, attribute, calls) => Array.from(html.matchAll(new RegExp(`${attribute}="([a-z-]+)"`, "g")), (found) => tab(key, found[1], calls));
  for (const name of names) {
    const calls = [];
    const { openAgentScreen } = loadFunctions(["openAgentScreen"], {
      state: { activeTool: "proxy" },
      mainTabs: tabs("tool", "main-tab(?: active)?\" data-tool", calls),
      proxyTabs: tabs("proxyTab", "data-proxy-tab", calls),
      els: { scanTabs: tabs("scanTool", "data-scan-tool", calls) },
      toggleSessionPage: () => calls.push("sessions"),
      setSessionPageView: (view) => calls.push(view),
      AGENT_SCREENS: vm.runInNewContext(`(${appSource.match(/const AGENT_SCREENS = ({[^]*?\n});/)[1]})`),
    });
    openAgentScreen(name);
    const inside = ["proxy", "templates", "sessions"].includes(calls[0]);
    assert.equal(calls.length, inside ? 2 : 1, `${name}: ${calls}`);
  }
});

test("a tab that is not saved is not sent", async () => {
  const f = fixture();
  f.app.save = async () => { throw new Error("not saved"); };
  f.say([card()]);
  f.press("Send");
  await settle();
  assert.deepEqual([f.posts(), f.failures], [[], ["not saved"]]);
  assert.equal(f.get("agentLog").all((node) => node.textContent === "Send" && node.tag === "button")[0].disabled, false);
});

test("Enter sends, and Shift+Enter and a composition do not", async () => {
  const f = fixture(), text = f.get("agentText");
  text.value = "Hello";
  for (const event of [{ shiftKey: true }, { isComposing: true }, { keyCode: 229 }]) {
    assert.ok(!text.fire("keydown", { key: "Enter", ...event }).prevented);
  }
  f.say([], { working: false });
  text.fire("keydown", { key: "Enter" });
  text.fire("keydown", { key: "Enter" });
  await settle();
  assert.deepEqual(f.posts(), [["/api/agent/message", { session_id: "s1", text: "Hello" }]]);
  assert.equal(text.value, "");
});

test("the arrows bring back what the person wrote, until it is edited", () => {
  const f = fixture(), text = f.get("agentText");
  const press = (key, more) => { const { prevented } = text.fire("keydown", { key, ...more }); return [text.value, !!prevented]; };
  assert.deepEqual(press("ArrowUp"), ["", false], "nothing was written yet");
  f.say([{ id: 1, kind: "you", text: "One" }, { id: 2, kind: "agent", text: "Hi" }, { id: 3, kind: "you", text: "Two\nlines" }], { unread: [{ text: "Three" }] });
  assert.deepEqual(press("ArrowDown"), ["", false]);
  for (const more of [{ isComposing: true }, { keyCode: 229 }, { metaKey: true }, { shiftKey: true }]) {
    assert.deepEqual(press("ArrowUp", more), ["", false]);
  }
  assert.deepEqual(press("ArrowUp"), ["Three", true]);
  assert.equal(f.get("agentSend").title, "Send");
  assert.deepEqual(press("ArrowUp"), ["Two\nlines", true]);
  assert.deepEqual(press("ArrowUp"), ["One", true]);
  assert.deepEqual(press("ArrowUp"), ["One", true], "the first one stays");
  assert.deepEqual(press("ArrowDown"), ["Two\nlines", true]);
  text.value = "Two\nother lines";
  assert.deepEqual(press("ArrowUp"), ["Two\nother lines", false], "the arrows are the field's again");
  text.value = "";
  assert.deepEqual(press("ArrowUp"), ["Three", true]);
  assert.deepEqual(press("ArrowDown"), ["", true]);

  f.say([card()]);
  assert.deepEqual(press("ArrowUp"), ["", false], "not while a card waits");
  f.controller.show("s2");
  assert.deepEqual(press("ArrowUp"), ["", false], "and not from another session");
});

test("a message of another agent says who sent it, and is not the person's to bring back", async () => {
  const f = fixture(), text = f.get("agentText"), NEXT = "Explain this request";
  f.app.language = "Korean";
  const marks = () => f.get("agentLog").all((node) => node.className === "session-actor")
    .map(({ attributes, title }) => [attributes["data-actor"], title, attributes["aria-label"]]);
  f.say([{ id: 1, kind: "you", text: "Mine" }, { id: 2, kind: "you", text: NEXT, from: "Claude", message: "m1" }]);
  assert.deepEqual(marks(), [["Claude", "Sent by Claude", "Sent by Claude"]]);
  f.say([], { unread: [{ text: "Its next", from: "Night shift" }] });
  assert.deepEqual(marks().pop(), ["Night shift", "Sent by Night shift", "Sent by Night shift"]);
  text.fire("keydown", { key: "ArrowUp" });
  assert.equal(text.value, "Mine");

  // Sent again it is still that agent's, which chose its language itself.
  f.say([{ id: 3, kind: "error", text: "Overloaded" }], { working: false });
  f.press("Try again");
  await settle();
  assert.deepEqual(f.posts(), [["/api/agent/message", { session_id: "s1", text: NEXT, from: "Claude" }]]);
});

test("a message that is refused stays in its field", async () => {
  const f = fixture({ refuse: { "/api/agent/message": "The agent is still working." } });
  f.get("agentText").value = "Hello";
  f.get("agentForm").fire("submit");
  await settle();
  assert.deepEqual([f.get("agentText").value, f.failures], ["Hello", ["The agent is still working."]]);
});

test("the request on screen goes with a message until it is taken off", async () => {
  const f = fixture();
  f.app.pointedAt = { key: "t1", label: "Replay 3. Orders", tab: 3 };
  f.get("agentToggle").fire("click");
  assert.equal(f.get("agentAboutLabel").textContent, "Replay 3. Orders");
  f.get("agentText").value = "This one?";
  f.get("agentForm").fire("submit");
  await settle();
  assert.deepEqual(f.calls.slice(-2), ["save", ["/api/agent/message", { session_id: "s1", text: "This one?", about: { label: "Replay 3. Orders", tab: 3 } }]]);

  f.get("agentAboutRemove").fire("click");
  assert.ok(f.get("agentAbout").classList.contains("hidden"));
  f.app.document.fire("click");
  await settle();
  assert.ok(f.get("agentAbout").classList.contains("hidden"));
  // Another one is another matter.
  f.app.pointedAt = { key: "r2", label: "#12 GET /a", request: 12 };
  f.app.document.fire("keyup");
  await settle();
  assert.equal(f.get("agentAboutLabel").textContent, "#12 GET /a");
  // A session that has loaded has one with no click.
  f.app.pointedAt = { key: "r3", label: "#3 GET /b", request: 3 };
  f.controller.point();
  assert.equal(f.get("agentAboutLabel").textContent, "#3 GET /b");
});

test("the button is a stop while it works, and what is typed stays with its session", async () => {
  const f = fixture(), text = f.get("agentText");
  f.say([], { working: true });
  f.get("agentForm").fire("submit");
  await settle();
  assert.deepEqual(f.posts(), [["/api/agent/stop", { session_id: "s1" }]]);
  assert.equal(f.get("agentSend").title, "Stop");
  text.value = "Next";

  f.controller.show("s2");
  assert.deepEqual([text.value, f.get("agentSend").title, f.controller.isWorking()], ["", "Send", false]);
  text.value = "Other";
  f.controller.show("s1");
  assert.equal(text.value, "Next");
});

test("the second click of a double click on Send does not stop what the first began", () => {
  const button = fixture().get("agentSend");
  assert.equal(button.fire("click", { detail: 1 }).prevented, undefined);
  assert.equal(button.fire("click", { detail: 2 }).prevented, true);
});

test("the button is there when an agent is, and says when a request waits", async () => {
  const none = fixture({ agents: { agents: [] } });
  await none.controller.start();
  assert.ok(none.get("agentToggle").classList.contains("hidden"));
  const f = fixture();
  await f.controller.start();
  assert.deepEqual(f.calls, ["/api/agent"]);
  for (const id of ["agentToggle", "askAgentButton"]) assert.ok(!f.get(id).classList.contains("hidden"), id);
  f.say([card()]);
  assert.ok(f.get("agentToggle").classList.contains("is-waiting"));
  f.get("agentToggle").fire("click");
  assert.ok(!f.get("agentToggle").classList.contains("is-waiting"));
  assert.equal(f.calls.at(-1), "/api/agent?models=old");
});

// A program as the picker shows it: a tick for what is chosen, and what stands beside a name.
const listed = ({ name, error, on, rows }) => [(on ? "✓ " : "") + name + (error ? ": " + error : ""),
  ...rows.map((row) => (row.on ? "✓ " : "") + row.label + (row.detail ? ` (${row.detail})` : ""))];

test("the picker offers the models of every program", async () => {
  const f = fixture();
  await f.controller.start();
  const open = async () => { f.get("agentModel").fire("click"); await settle(); return f.picks.at(-1); };
  assert.deepEqual([f.get("agentModel").textContent, f.get("agentEffort").textContent], ["Opus 5.5", "Medium"]);
  assert.equal(f.get("agentModel").attributes["data-actor"], "claude");
  const [claude, codex] = await open();
  assert.deepEqual(listed(claude), ["✓ Claude Code", "✓ Opus 5.5 (Default)", "Haiku 4.5"]);
  assert.deepEqual(listed(codex), ["Codex: Not logged in", "Default"]);
  f.get("agentEffort").fire("click");
  await settle();
  const labels = (sections) => sections.map(({ label, rows }) => [label, ...rows.map((row) => (row.on ? "✓ " : "") + row.label)]);
  assert.deepEqual(labels(f.menus[0]), [["Effort", "Low", "✓ Medium", "Extra high"], ["Speed", "✓ Standard", "Fast"]]);
  f.menus[0][0].rows[2].pick();
  await settle();
  assert.deepEqual(f.posts()[0], ["/api/agent/choice", { session_id: "s1", agent: "claude", effort: "xhigh" }]);
  assert.equal(f.get("agentEffort").textContent, "Extra high");
  // The level goes along to another model of the same agent, not to another agent.
  claude.rows[1].pick();
  await settle();
  codex.rows[0].pick();
  await settle();
  assert.deepEqual(f.posts().slice(1).map(([, body]) => body), [
    { session_id: "s1", agent: "claude", model: "haiku", effort: "xhigh" }, { session_id: "s1", agent: "codex" }]);
  assert.equal(f.get("agentModel").textContent, "Codex");
  assert.equal(f.get("agentModel").attributes["data-actor"], "codex");
  assert.deepEqual((await open()).map(listed), [["Claude Code", "Opus 5.5 (Default)", "Haiku 4.5"], ["✓ Codex: Not logged in", "✓ Default"]]);
  assert.ok(f.get("agentEffort").classList.contains("hidden"));

  // Chosen before, and not in the list the program gives now.
  f.say([], { choice: { agent: "claude", model: "gone" } });
  assert.equal(f.get("agentModel").textContent, "gone");
  assert.deepEqual(listed((await open())[0]), ["✓ Claude Code", "Opus 5.5 (Default)", "Haiku 4.5", "✓ gone"]);
});

test("one press goes to a model of the other program", async () => {
  const agents = structuredClone(AGENTS);
  agents.agents[1] = { id: "codex", name: "Codex", model: "sol", models: [
    { id: "sol", name: "GPT-6-Sol", efforts: ["low"] }, { id: "astra", name: "GPT-6-Astra", efforts: ["low"] }] };
  const f = fixture({ agents });
  await f.controller.start();
  f.say([], { choice: { agent: "claude", model: "opus", effort: "xhigh", fast: true } });
  f.get("agentModel").fire("click");
  await settle();
  f.picks[0][1].rows[1].pick();
  await settle();
  // The effort and the speed were the other program's.
  assert.deepEqual(f.posts(), [["/api/agent/choice", { session_id: "s1", agent: "codex", model: "astra" }]]);
  assert.equal(f.get("agentModel").textContent, "GPT-6-Astra");
});

test("another session starts with the model picked last, and an answer that comes late is not its choice", async () => {
  const f = fixture();
  await f.controller.start();
  const pick = async (row) => { f.get("agentModel").fire("click"); await settle(); f.picks.at(-1)[0].rows[row].pick(); };
  await pick(1);
  await settle();
  f.controller.show("s2");
  assert.equal(f.get("agentModel").textContent, "Haiku 4.5");
  f.say([], { conversation: "c2", choice: { agent: "claude", model: "haiku" } });
  await pick(0);
  f.controller.show("s1");
  f.say([], { choice: { agent: "claude", model: "haiku" } });
  await settle();
  assert.equal(f.get("agentModel").textContent, "Haiku 4.5");
});

test("a model that a program for security work covers says so", async () => {
  const f = fixture({ agents: { agents: [{ id: "codex", name: "Codex", model: "sol", models: [
    { id: "sol", name: "GPT-6-Sol", efforts: [], access: "daybreakBlue" }, { id: "astra", name: "GPT-6-Astra", efforts: [] }] }] } });
  await f.controller.start();
  assert.equal(f.get("agentModel").textContent, "GPT-6-Sol · Daybreak Blue");
  f.get("agentModel").fire("click");
  await settle();
  assert.deepEqual(listed(f.picks[0][0]), ["✓ Codex", "✓ GPT-6-Sol (Daybreak Blue · Default)", "GPT-6-Astra"]);
});

test("the picker can have the lists read again, and shows what they are then", async () => {
  const agents = { agents: [{ id: "claude", name: "Claude Code", models: [], error: "Not logged in" }] };
  const f = fixture({ agents });
  await f.controller.start();
  f.get("agentModel").fire("click");
  await settle();
  assert.equal(f.picks[0][0].error, "Not logged in");
  agents.agents = AGENTS.agents;
  const again = await f.app.reread();
  assert.equal(f.calls.at(-1), "/api/agent?models=all");
  assert.deepEqual(again.map(({ name }) => name), ["Claude Code", "Codex"]);
  assert.equal(f.get("agentModel").textContent, "Opus 5.5", "the button too");
});

test("the picker shows one program, and a search looks through all of them", () => {
  const { modelPickerGroups } = loadFunctions(["modelPickerGroups"]);
  const programs = [
    { id: "claude", name: "Claude Code", rows: [{ label: "Opus 5.6", detail: "Default" }, { label: "Sonnet 5.6" }] },
    { id: "codex", name: "Codex", rows: [{ label: "GPT-6-Sol", detail: "Daybreak Blue" }, { label: "GPT-5.6-Luna" }] }];
  const found = (shown, query) => Array.from(modelPickerGroups(programs, shown, query), ({ name, rows }) => [name, ...rows.map((row) => row.label)]);
  assert.deepEqual(found("codex", " "), [["Codex", "GPT-6-Sol", "GPT-5.6-Luna"]]);
  assert.deepEqual(found("codex", "5.6"), [["Claude Code", "Opus 5.6", "Sonnet 5.6"], ["Codex", "GPT-5.6-Luna"]]);
  assert.deepEqual(found("claude", "gpt SOL"), [["Codex", "GPT-6-Sol"]]);
  assert.deepEqual(found("claude", "daybreak"), [["Codex", "GPT-6-Sol"]]);
  assert.deepEqual(found("claude", "gemini"), []);
});

test("Fast is offered where the model has it, and is on only when the person chose it", async () => {
  const f = fixture();
  await f.controller.start();
  const speed = async () => {
    f.get("agentEffort").fire("click");
    await settle();
    return f.menus.at(-1).find(({ label }) => label === "Speed")?.rows;
  };
  const label = (of = f) => of.get("agentEffort").textContent;
  const pick = async (row) => { row.pick(); await settle(); };
  assert.equal(label(), "Medium");
  await pick((await speed())[1]);
  assert.deepEqual(f.posts()[0], ["/api/agent/choice", { session_id: "s1", agent: "claude", fast: true }]);
  assert.equal(label(), "Medium · Fast");
  assert.deepEqual((await speed()).map(({ label, on }) => [label, on]), [["Standard", false], ["Fast", true]]);
  // It goes along with another effort, as the effort goes along with it.
  await pick(f.menus.at(-1)[0].rows[2]);
  assert.deepEqual(f.posts().at(-1)[1], { session_id: "s1", agent: "claude", effort: "xhigh", fast: true });
  await pick((await speed())[0]);
  assert.deepEqual(f.posts().at(-1)[1], { session_id: "s1", agent: "claude", effort: "xhigh", fast: false });
  assert.equal(label(), "Extra high");
  f.say([], { choice: { agent: "claude", model: "haiku" } });
  assert.equal(await speed(), undefined);

  // On in the program itself.
  const agents = structuredClone(AGENTS);
  agents.agents[0].models[0].fast = true;
  const own = fixture({ agents });
  await own.controller.start();
  assert.equal(label(own), "Medium · Fast");
});

const you = (id) => ({ id, kind: "you", text: "Look " + id });
const step = (id, text = "Step " + id, more) => ({ id, kind: "step", text, ...more });
const answer = (id, took) => ({ id, kind: "agent", text: "Answer " + id, took });
const folds = (f) => f.get("agentLog").all((node) => node.tag === "details");

test("steps are one line where they stood as soon as something follows them, also while it works", () => {
  const f = fixture();
  f.say([you(1), step(2), step(3), step(4)]);
  assert.deepEqual(f.shown().slice(0, 4), ["Look 1", "Step 2", "Step 3", "Step 4"], "while they are what it does");
  f.say([answer(5)]);
  assert.deepEqual(f.shown().slice(0, 3), ["Look 1", "3 stepsStep 2Step 3Step 4", "Answer 5"]);
  // The next ones are another line, and one alone is none.
  f.say([step(6)]);
  f.say([step(7, "Step 7", { record_id: "r7" })]);
  assert.deepEqual(f.shown().slice(2, 5), ["Answer 5", "Step 6", "Step 7"]);
  f.say([answer(8), step(9), answer(10, 130)], { working: false });
  assert.deepEqual(f.shown(), ["Look 1", "3 stepsStep 2Step 3Step 4", "Answer 5", "2 stepsStep 6Step 7", "Answer 8", "Step 9", "Answer 10Worked for 2m 10s"]);
  const [first, second] = folds(f);
  assert.deepEqual([first.children[0].tag, first.open, second.open], ["summary", false, false]);
  assert.equal(second.children[2].title, "Step 7", "a line that is cut says all of it");
  f.press("Step 7");
  assert.deepEqual(f.calls, ["record r7"]);
  // One that ran on after its answer is not lost, nor when the stream starts again.
  f.say([step(11), step(12), you(13)]);
  assert.deepEqual(f.shown().slice(6, 9), ["Answer 10Worked for 2m 10s", "2 stepsStep 11Step 12", "Look 13"]);
  f.say([you(1), step(2), step(3), step(4), answer(5)]);
  assert.equal(folds(f)[0], first);
  f.say([], { conversation: "c2", working: false });
  assert.deepEqual(f.shown(), []);
});

test("a card that was sent has no line, and cuts no stretch of steps", () => {
  const f = fixture();
  f.say([you(1), step(2), step(3), card("waiting", { id: 4 })]);
  // A helper goes on beside the card.
  f.say([step(5), step(6), answer(7)]);
  assert.deepEqual(f.shown().filter((line) => /^2 steps/.test(line)), ["2 stepsStep 2Step 3", "2 stepsStep 5Step 6"]);
  f.say([card("sent", { id: 4 }), step(8), answer(9)], { working: false });
  assert.deepEqual(f.shown().filter(Boolean), ["Look 1", "4 stepsStep 2Step 3Step 5Step 6", "Answer 7", "Step 8", "Answer 9"]);
  assert.equal(folds(f).length, 1);
});

test("a card cuts a stretch of steps, and what was not sent stays in view", () => {
  const f = fixture();
  f.say([you(1), step(2), step(3), card("waiting", { id: 4 })]);
  assert.equal(f.shown()[1], "2 stepsStep 2Step 3");
  f.say([card("skipped", { id: 4 }), step(5), step(6), step(7, "Stopped", { stays: true })], { working: false });
  assert.deepEqual(f.shown(), ["Look 1", "2 stepsStep 2Step 3", "Skipped GET http://example.com/a", "2 stepsStep 5Step 6", "Stopped"]);
  assert.equal(f.get("agentLog").children[2].title, "Skipped GET http://example.com/a");
  // Nothing follows an end without an answer, and an error does.
  f.say([you(8), step(9), step(10)], { working: false });
  f.say([you(11), step(12), step(13), { id: 14, kind: "error", text: "Not logged in" }], { working: false });
  assert.deepEqual(f.shown().slice(5, 10), ["Look 8", "2 stepsStep 9Step 10", "Look 11", "2 stepsStep 12Step 13", "Not logged in"]);
});

test("the line says what was done, by the words of Sniper alone", () => {
  const read = (id, record = "r" + id, text = "Read GET /a") => step(id, text, { record_id: record });
  for (const [steps, says] of [
    [[read(2), read(3), step(4, "Searched HTTP"), step(5, "Searched for “a”")], "Read 2 requests, searched 2 times"],
    // Two parts of one request.
    [[read(2, "r"), read(3, "r")], "Read 1 request"],
    [[step(2, "Searched #1 for “b”", { record_id: "r1" }), read(3), step(4, "Sent GET /a 200", { record_id: "r4", tab_id: "t" })], "Read 1 request, searched 1 time, sent 1 request"],
    [[read(2), step(3, "Read Findings"), step(4, "Read Replay tab “a”", { tab_id: "t" })], "Read 1 request, 2 more steps"],
    [[step(2, "Changed Scope"), read(3, "r3", "Read the finding “Read GET /a”")], "2 steps"],
  ]) {
    const f = fixture();
    f.say([you(1), ...steps, answer(9)]);
    assert.equal(folds(f)[0].children[0].textContent, says);
  }
});

test("Keep steps open changes what is on screen, and not what the person folded by hand", async () => {
  const f = fixture();
  f.say([you(1), step(2), step(3), answer(4), step(5), step(6), answer(7)]);
  const option = async () => {
    f.get("agentMore").fire("click");
    await settle();
    return f.menus.at(-1).flatMap(({ rows }) => rows).find(({ label }) => label === "Keep steps open");
  };
  const { on, check, pick } = await option();
  assert.deepEqual([on, check], [false, true]);
  const [first, second] = folds(f);
  first.children[0].fire("click");
  pick();
  assert.deepEqual([first.open, second.open, f.app.stepsOpen], [false, true, true]);
  f.say([step(8), step(9), answer(10)]);
  assert.equal(folds(f)[2].open, true);
  (await option()).pick();
  assert.deepEqual([(await option()).on, ...folds(f).map(({ open }) => open)], [false, false, false, false]);

  // As the settings are read after a start, before what was said and after it.
  const again = fixture();
  again.say([you(1), step(2), step(3), answer(4)]);
  again.app.stepsOpen = true;
  again.controller.openSteps();
  again.say([step(5), step(6), answer(7)]);
  assert.deepEqual(folds(again).map(({ open }) => open), [true, true]);
});

test("a conversation of an older version folds as well", () => {
  const f = fixture();
  f.say([you(1), step(2, "Read GET /a"), step(3, "Read GET /b", { record_id: "r3" }), answer(4), step(5), { id: 6, kind: "agent", text: "Done" }], { working: false });
  assert.deepEqual(f.shown(), ["Look 1", "Read 1 request, 1 more stepRead GET /aRead GET /b", "Answer 4", "Step 5", "Done"]);
});

test("steps are not folded under who is reading them, or has selected some", () => {
  const f = fixture(), log = f.get("agentLog");
  f.say([you(1), step(2), step(3)]);
  Object.assign(log, { scrollHeight: 1000, scrollTop: 100 });
  f.say([answer(4, 12)], { working: false });
  assert.deepEqual(f.shown(), ["Look 1", "Step 2", "Step 3", "Answer 4Worked for 12s"]);
  f.get("agentEnd").fire("click");
  assert.deepEqual(f.shown(), ["Look 1", "2 stepsStep 2Step 3", "Answer 4Worked for 12s"]);

  const chosen = { isCollapsed: false, anchorNode: log };
  f.app.document.getSelection = () => chosen;
  log.scrollTop = 600;
  f.say([you(5), step(6), step(7), answer(8)]);
  assert.equal(folds(f).length, 1);
  chosen.isCollapsed = true;
  f.say([step(9)]);
  assert.equal(folds(f).length, 2);
});

test("the answer that ends a turn can be copied", async () => {
  const f = fixture();
  const done = () => f.get("agentLog").all((node) => node.className === "agent-done");
  f.say([{ id: 1, kind: "you", text: "Look" }, { id: 2, kind: "agent", text: "Looking" }, { id: 3, kind: "agent", text: "It is **open**" }]);
  assert.equal(done().length, 0, "not while it works");
  f.say([{ id: 3, kind: "agent", text: "It is **open**", took: 49 }], { working: false });
  assert.deepEqual(done().map((node) => node.textContent), ["Worked for 49s"]);
  const [copy] = done()[0].children;
  assert.equal(copy.attributes["aria-label"], "Copy");
  copy.fire("click");
  await settle();
  assert.deepEqual(f.calls, ["copy It is **open**"], "as the agent wrote it");
  assert.ok(copy.classList.contains("is-copied"));

  const refused = fixture({ refuse: { copy: "Not allowed" } });
  refused.say([{ id: 1, kind: "agent", text: "Hi", took: 1 }], { working: false });
  refused.get("agentLog").all((node) => node.className === "agent-copy")[0].fire("click");
  await settle();
  assert.deepEqual(refused.failures, ["Not allowed"]);
});

test("subagents are switched where the program has them", async () => {
  const agents = structuredClone(AGENTS);
  agents.agents[0].helpers = true;
  const f = fixture({ agents });
  await f.controller.start();
  const menu = async () => {
    f.get("agentMode").fire("click");
    await settle();
    return f.menus.at(-1).map(({ label, rows }) => [label, ...rows.map((row) => (row.on ? "✓ " : "") + row.label)]);
  };
  const may = ["Permission", "Look only", "✓ Ask before sending", "Send in Scope", "Ask when risky", "Never ask"];
  assert.deepEqual(await menu(), [may, [undefined, "Subagents"]]);
  assert.ok(f.menus.at(-1)[1].rows[0].check, "said to be one that is on or off");
  f.menus.at(-1)[1].rows[0].pick();
  await settle();
  assert.deepEqual(f.posts(), [["/api/agent/choice", { session_id: "s1", agent: "claude", helpers: true }]]);
  assert.deepEqual((await menu())[1], [undefined, "✓ Subagents"]);
  f.menus.at(-1)[0].rows[3].pick();
  await settle();
  assert.deepEqual(f.posts().at(-1), ["/api/agent/settings", { session_id: "s1", mode: "any" }]);
  f.say([], { choice: { agent: "codex" } });
  assert.deepEqual(await menu(), [may]);
});

test("the mode that never asks stands out", () => {
  const f = fixture(), mode = f.get("agentMode");
  f.say([]);
  assert.ok(!mode.classList.contains("is-unasked"));
  f.say([], { mode: "never" });
  assert.deepEqual([mode.textContent, mode.classList.contains("is-unasked")], ["Never ask", true]);
});

test("every program the panel can name has a glyph", () => {
  const rust = fs.readFileSync(path.join(__dirname, "../src/agent.rs"), "utf8").replace(/\r\n/g, "\n");
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8").toLowerCase();
  const ids = [...rust.match(/pub fn id\(self\)[^]*?\n    \}/)[0].matchAll(/=> "(\w+)"/g)].map(([, id]) => id);
  assert.equal(ids.length, 4);
  for (const id of ids) assert.match(css, new RegExp(`\\[data-actor="${id}" i\\] \\{\\s*--actor-glyph`), id);
});

test("a turn that takes long says for how long it has run", (t) => {
  t.mock.timers.enable({ apis: ["Date", "setInterval"], now: 1e12 });
  const f = fixture(), time = () => f.get("agentWorkingTime").textContent;
  f.say([], { working_ms: 0 });
  t.mock.timers.tick(9000);
  assert.equal(time(), "");
  t.mock.timers.tick(1000);
  assert.equal(time(), "10s");
  // A change comes a moment after the server looked at its clock.
  t.mock.timers.tick(55005);
  f.say([], { working_ms: 65000 });
  assert.equal(time(), "1m 5s");
  // The agent came to another message.
  f.say([], { working_ms: 0 });
  assert.equal(time(), "");
  t.mock.timers.tick(12000);
  assert.equal(time(), "12s");
  f.say([], { working: false });
  assert.equal(time(), "");
  t.mock.timers.tick(20000);
  assert.equal(time(), "");
  // A window that opens on it later.
  f.controller.show("s2");
  f.say([], { conversation: "c2", working_ms: 125000 });
  assert.equal(time(), "2m 5s");
});

test("what comes next is offered after a turn that sent something", async () => {
  const f = fixture();
  const sent = { id: 2, kind: "step", text: "Sent GET /a 200", record_id: "r1", tab_id: "t1" };
  f.say([{ id: 1, kind: "you", text: "Try" }, sent, { id: 3, kind: "agent", text: "It is open." }], { working: false });
  assert.ok(!f.get("agentNext").classList.contains("hidden"));
  f.press("Write up as finding");
  await settle();
  assert.equal(f.posts()[0][1].text, "Write up as finding");
  f.say([{ id: 4, kind: "you", text: "Thanks" }, { id: 5, kind: "agent", text: "Sure" }], { working: false });
  assert.ok(f.get("agentNext").classList.contains("hidden"));
});

test("a turn that wrote its finding is not asked for it again, and one that was stopped for nothing", () => {
  const f = fixture();
  const offered = () => (f.get("agentNext").classList.contains("hidden") ? []
    : f.get("agentNext").children.filter((node) => !node.classList.contains("hidden")).map((node) => node.textContent));
  const sent = (id) => ({ id, kind: "step", text: "Sent GET /a 200", record_id: "r1", tab_id: "t1" });
  f.say([{ id: 1, kind: "you", text: "Try" }, sent(2), { id: 3, kind: "step", text: "Added the finding “Open”", record_id: "r1" }], { working: false });
  assert.deepEqual(offered(), ["Check other endpoints"]);
  f.say([{ id: 4, kind: "you", text: "Again" }, sent(5), { id: 6, kind: "step", text: "Stopped", stays: true }], { working: false });
  assert.deepEqual(offered(), []);
  f.say([{ id: 7, kind: "you", text: "Go on" }, sent(8)], { working: false });
  assert.deepEqual(offered(), ["Write up as finding", "Check other endpoints"]);
  // The panel knows both steps by their words.
  const rust = (name) => fs.readFileSync(path.join(__dirname, "../src", name), "utf8");
  assert.ok(rust("bin/sniper-cli/mcp.rs").includes('"Added the finding “{}”"'));
  assert.ok(rust("agent.rs").includes('STOPPED: &str = "Stopped"'));
});

test("a turn that failed can be tried again, with the request it was about", async () => {
  const f = fixture();
  const offered = () => f.get("agentNext").children.filter((node) => !node.classList.contains("hidden")).map((node) => node.textContent);
  const failed = (you, at) => [{ id: at, kind: "you", ...you }, { id: at + 1, kind: "step", text: "Sent GET /a 200", record_id: "r1", tab_id: "t1" }, { id: at + 2, kind: "error", text: "Overloaded" }];
  // What is on screen now is another request.
  f.app.pointedAt = { key: "r9", label: "#99 GET /z", request: 99 };
  f.get("agentToggle").fire("click");
  f.say(failed({ text: "This one?", about: "#12 GET /a?b=#3" }, 1));
  assert.ok(f.get("agentNext").classList.contains("hidden"), "not while it works on");
  f.say([], { working: false });
  assert.deepEqual([f.get("agentNext").classList.contains("hidden"), offered()], [false, ["Try again"]]);
  f.press("Try again");
  f.press("Try again");
  await settle();
  // A double click comes before the window hears of the first.
  assert.ok(f.get("agentNext").classList.contains("hidden"));
  f.say(failed({ text: "And this?", about: "Replay 3. Orders" }, 4), { working: false });
  f.press("Try again");
  await settle();
  f.say(failed({ text: "All of them" }, 7), { working: false });
  f.press("Try again");
  await settle();
  assert.deepEqual(f.posts().map(([, { text, about }]) => [text, about]), [
    ["This one?", { label: "#12 GET /a?b=#3", request: 12 }],
    ["And this?", { label: "Replay 3. Orders", tab: 3 }],
    ["All of them", undefined]]);

  f.say([{ id: 10, kind: "you", text: "Hm" }, { id: 11, kind: "agent", text: "Done" }], { working: false });
  assert.ok(f.get("agentNext").classList.contains("hidden"));
});

test("the conversation before this one can be gone back to", async () => {
  const f = fixture(), more = f.get("agentMore"), log = f.get("agentLog");
  const menu = async () => { more.fire("click"); await settle(); return f.menus.at(-1).flatMap(({ rows }) => rows); };
  const said = [{ id: 1, kind: "you", text: "Hello" }];
  f.say(said, { working: false });
  assert.deepEqual((await menu()).map((row) => row.label), ["New conversation", "Add file", "Keep steps open"]);
  f.say([], { conversation: "c2", working: false, previous: true });
  const rows = await menu();
  assert.deepEqual(rows.map((row) => row.label), ["Previous conversation", "Add file", "Keep steps open"], "an empty one has a way back too");
  rows[0].pick();
  await settle();
  assert.deepEqual(f.posts(), [["/api/agent/previous", { session_id: "s1" }]]);

  f.say([{ id: 1, kind: "you", text: "Other" }], { conversation: "c2", working: false, previous: true });
  assert.deepEqual((await menu()).map((row) => row.label), ["New conversation", "Previous conversation", "Add file", "Keep steps open"]);
  // It opens at its end, wherever the other was scrolled to.
  Object.assign(log, { scrollHeight: 1000, scrollTop: 100 });
  f.say(said, { working: false, previous: true });
  assert.deepEqual([f.shown(), log.scrollTop], [["Hello"], 1000]);
  f.controller.show("s2");
  assert.deepEqual((await menu()).map((row) => row.label), ["Add file", "Keep steps open"]);
});

// The clipboard as a browser gives it: an item for each file, and the same
// files once more.
const clipboard = (...files) => ({
  items: [{ kind: "string" }, ...files.map((file) => ({ kind: "file", getAsFile: () => file }))], files, types: ["Files"], getData: () => "",
});
const paste = async (f, data) => {
  const event = f.get("agentPanel").fire("paste", { clipboardData: data });
  await settle();
  return event;
};
const held = (f) => f.get("agentImages").all((node) => node.tag === "img").map((node) => node.src);
const send = async (f, words = "") => { f.get("agentText").value = words; f.get("agentForm").fire("submit"); await settle(); };
const sent = (f) => f.posts().filter(([url]) => url === "/api/agent/message").map(([, { text, pictures }]) => [text, pictures]);

test("an image above the field leaves the log at its end, or where it is read", async () => {
  const f = fixture();
  const log = f.get("agentLog"), row = f.get("agentImages");
  const { toggle } = row.classList;
  // The row takes its height from the log.
  row.classList.toggle = (...change) => { toggle(...change); log.clientHeight = 330; };
  for (const [top, then] of [[600, 1000], [100, 100]]) {
    Object.assign(log, { clientHeight: 400, scrollHeight: 1000, scrollTop: top });
    await paste(f, clipboard(png("a")));
    assert.equal(log.scrollTop, then);
    f.get("agentText").fire("input");
    assert.equal(log.scrollTop, then, "while the person types");
  }
});

test("an image that is pasted or dropped goes with the message, and words are not needed", async () => {
  const f = fixture();
  assert.ok((await paste(f, clipboard(png("a")))).prevented);
  assert.deepEqual(held(f), [inUrl("a")]);
  // WebKit can give files and no items.
  await paste(f, { ...clipboard(png("b")), items: [] });
  const drop = (kind, target, types, files) => {
    const dataTransfer = { types, items: [], files };
    return { ...f.app.document.fire(kind, { target, dataTransfer }), dataTransfer };
  };
  const inside = { closest: (selector) => (selector === "#agentPanel" ? {} : null) };
  assert.deepEqual([drop("dragover", inside, ["Files"], []).dataTransfer.dropEffect], ["copy"]);
  drop("drop", inside, ["Files"], [png("c")]);
  await settle();
  assert.deepEqual(held(f), [inUrl("a"), inUrl("b"), inUrl("c")]);
  await send(f, "Look");
  await send(f);
  assert.deepEqual(sent(f), [["Look", [inBody("a"), inBody("b"), inBody("c")]]], "they are gone with it");
  await paste(f, clipboard(png("d")));
  await send(f);
  assert.deepEqual(sent(f)[1], ["", [inBody("d")]]);

  // A file beside the panel does not open in the place of Sniper, and what
  // takes a file or a dragged tab does so still.
  const beside = { closest: () => null }, editor = { closest: (selector) => (selector.includes(":read-write") ? {} : null) };
  // One that cannot be written in takes none: WebKit leaves the page for it.
  const locked = { closest: (selector) => (/(^|, )input(,|$)/.test(selector) ? {} : null) };
  assert.ok(drop("drop", locked, ["Files"], [png("e")]).prevented);
  const other = drop("dragover", beside, ["Files"], []);
  assert.deepEqual([other.prevented, other.dataTransfer.dropEffect], [true, "none"]);
  assert.ok(drop("drop", beside, ["Files"], [png("e")]).prevented);
  assert.ok(!drop("drop", editor, ["Files"], [png("e")]).prevented);
  assert.ok(!drop("dragover", inside, ["text/plain"], []).prevented);
  await settle();
  assert.deepEqual([held(f), f.failures], [[], []]);
});

// Render's frame and that of a page the agent made take a drop themselves.
test("a frame gets no file from outside the window, and the pointer as ever", () => {
  const { app: { document } } = fixture(), page = document.documentElement;
  const isLeftOut = () => page.classList.contains("is-pointer-away");
  assert.ok(!isLeftOut());
  page.fire("mouseleave");
  document.fire("dragover", { target: page, dataTransfer: { types: ["Files"], items: [], files: [] } });
  assert.ok(isLeftOut(), "no pointer moves while a file is dragged");
  document.fire("mousemove");
  assert.ok(!isLeftOut());
  const styles = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  assert.match(styles, /\.is-pointer-away \.render-frame \{\s*pointer-events: none;/);
});

test("words are pasted as ever", async () => {
  const f = fixture();
  const text = { items: [{ kind: "string", type: "text/plain" }], files: [], types: ["text/plain"] };
  assert.ok(!(await paste(f, text)).prevented);
  // Words that are copied out of a document come with a page of it.
  const page = { ...clipboard(new File(["%PDF"], "page.pdf", { type: "application/pdf" })), getData: () => "A few words" };
  assert.ok(!(await paste(f, page)).prevented);
  assert.deepEqual([held(f), chips(f), f.failures], [[], [], []]);
});

const chips = (f) => f.get("agentImages").children.filter((node) => node.className === "agent-chip").map((node) => node.children[0].textContent);
const files = (f) => f.posts().filter(([url]) => url === "/api/agent/message").map(([, body]) => [body.text, body.files, body.pictures]);

test("a text file that is pasted, dropped or chosen goes with the message, beside its images", async () => {
  const f = fixture();
  const log = new File(["one\ntwo"], "app.log"), names = (words) => ({ getData: (type) => (type === "text/plain" ? words : "") });
  assert.ok((await paste(f, clipboard(log))).prevented);
  // Chrome gives the name of a copied file as words.
  assert.ok((await paste(f, { ...clipboard(new File(["{}"], "a.json")), ...names("a.json") })).prevented);
  f.get("agentAddFile").files = [png("a"), new File(["<svg/>"], "a.svg", { type: "image/svg+xml" })];
  f.get("agentAddFile").fire("change");
  await settle();
  assert.deepEqual([chips(f), held(f), f.failures], [["app.log", "a.json", "a.svg"], [inUrl("a")], []]);
  const remove = (name) => f.get("agentImages").all((node) => node.attributes["aria-label"] === "Remove " + name)[0].fire("click");
  remove("a.json");
  assert.deepEqual(chips(f), ["app.log", "a.svg"]);
  await send(f, "What failed?");
  assert.deepEqual(files(f), [["What failed?", [{ name: "app.log", text: "one\ntwo" }, { name: "a.svg", text: "<svg/>" }], [inBody("a")]]]);
  assert.deepEqual([chips(f), held(f)], [[], []]);
  // Words are not needed.
  await paste(f, clipboard(new File([""], "empty.txt")));
  await send(f);
  assert.deepEqual(files(f)[1], ["", [{ name: "empty.txt", text: "" }], undefined]);
});

test("a file is told by what is in it, and one that is no text is said", async () => {
  const f = fixture(), bytes = (...all) => new Uint8Array(all);
  const kept = [
    ["utf8.csv", [bytes(0xEF, 0xBB, 0xBF), "ㄱ,1"], "ㄱ,1"],
    // PowerShell writes a log so.
    ["le.log", [bytes(0xFF, 0xFE, 0x41, 0, 0x31, 0x31)], "A\u3131"],
    ["be.log", [bytes(0xFE, 0xFF, 0, 0x41)], "A"],
    ["program.exe", ["a text"], "a text"],
    ["two.txt", ["\ufeff\ufeffa"], "\ufeffa"],
  ];
  await paste(f, clipboard(...kept.map(([name, parts]) => new File(parts, name))));
  await send(f);
  assert.deepEqual(files(f)[0][1], kept.map(([name, , text]) => ({ name, text })));

  const only = "Only text files and images can be sent.", large = "A file has 2 MB at most.", mega = 1024 * 1024;
  for (const [parts, why] of [
    [["%PDF-1.7\n%", bytes(0xE2, 0xE3, 0xCF, 0xD3)], only],
    [["PK\x03\x04\0\0"], only],
    // Zeros without the two bytes that say so.
    [[bytes(0x41, 0, 0x42, 0)], only],
    [["a".repeat(2 * mega + 1)], large],
    // As UTF-8 it is larger than the file.
    [[bytes(0xFF, 0xFE), new Uint16Array(mega - 1).fill(0xAC00)], large],
    // It is what it is, however large.
    [["%PDF", bytes(0xE2, 0xE3), "a".repeat(2 * mega)], only],
    // The end of what is looked at goes through a letter.
    [["a", "가".repeat(mega)], large],
  ]) {
    await paste(f, clipboard(new File(parts, "a.txt")));
    assert.deepEqual([f.failures.splice(0), chips(f)], [[why], []]);
  }
  const folder = { name: "logs", type: "", size: 96, slice: () => ({ arrayBuffer: async () => { throw new Error("NotReadableError"); } }) };
  await paste(f, clipboard(folder));
  assert.deepEqual([f.failures.splice(0), chips(f)], [["This file cannot be read."], []]);
});

test("a message shows its files as those of the agent, and Try again sends them once more", async () => {
  const f = fixture(), log = file("app.log"), says = { text: "What failed?", files: [log] };
  f.say([{ id: 1, kind: "you", ...says, pictures: ["p1"] }], { unread: [{ text: "", files: [file("b.csv")] }] });
  const rows = f.get("agentLog").all((node) => node.className === "agent-file");
  assert.deepEqual(rows.map((row) => row.textContent), ["app.log12 BSave", "b.csv12 BSave"]);
  f.app.request = async (url, options) => {
    f.calls.push([url, options && JSON.parse(options.body)]);
    return { ok: true, status: 204, text: async () => "one", blob: async () => png("a"), json: async () => ({}) };
  };
  f.press("app.log12 B");
  await settle();
  assert.deepEqual(f.app.files.map(({ name, text }) => [name, text]), [["app.log", "one"]]);
  f.say([{ id: 1, kind: "you", ...says, pictures: ["p1"] }, { id: 2, kind: "error", text: "Overloaded" }], { working: false });
  f.press("Try again");
  await settle();
  assert.deepEqual(files(f), [["What failed?", [{ name: "app.log", text: "one" }], [inBody("a")]]]);
  assert.deepEqual(f.failures, []);
});

test("cells of a spreadsheet are pasted as their words, and any other picture as one", async () => {
  const f = fixture(), given = (html, plain) => ({ ...clipboard(png("a")), getData: (type) => ({ "text/html": html, "text/plain": plain })[type] || "" });
  assert.ok(!(await paste(f, given("<meta><TABLE border=0><tr><td>a", "a\tb"))).prevented);
  assert.deepEqual([held(f), f.failures], [[], []]);
  // A table without words, and a picture that is copied from a page.
  for (const data of [given("<table><tr><td><img>", ""), given('<img src="http://example.com/table.png">', "http://example.com/table.png"), given("", "a")]) {
    assert.ok((await paste(f, data)).prevented);
  }
  assert.equal(held(f).length, 3);
});

test("what is no image, or one too many, is said and the others stay", async () => {
  const f = fixture();
  const other = "Only PNG, JPEG, GIF and WebP images can be sent.";
  await paste(f, clipboard(png("a"), new Blob(["BM\0"], { type: "image/bmp" })));
  assert.deepEqual(held(f), [inUrl("a")]);
  assert.deepEqual(f.failures.splice(0), [other]);
  await paste(f, clipboard(..."bcdefg".split("").map((name) => png(name))));
  assert.deepEqual(held(f), ["a", "b", "c", "d", "e"].map((name) => inUrl(name)));
  assert.deepEqual(f.failures.splice(0), ["A message takes 5 images and files at most."]);
  f.app.openImage = async () => { throw new Error("EncodingError"); };
  f.get("agentImages").all((node) => node.attributes["aria-label"] === "Remove image 2")[0].fire("click");
  assert.deepEqual(held(f), ["a", "c", "d", "e"].map((name) => inUrl(name)));
  await paste(f, clipboard(png("f")));
  assert.deepEqual([held(f).length, f.failures], [4, ["This image cannot be read."]]);
});

test("a message that is not taken leaves its images in the field, and each session has its own", async () => {
  const f = fixture({ refuse: { "/api/agent/message": "Mini takes no images." } });
  await paste(f, clipboard(png("a")));
  await send(f, "Look");
  assert.deepEqual([f.failures, held(f), f.get("agentText").value], [["Mini takes no images."], [inUrl("a")], "Look"]);
  f.controller.show("s2");
  assert.deepEqual([held(f), f.get("agentText").value], [[], ""]);
  await paste(f, clipboard(png("b")));
  f.controller.show("s1");
  assert.deepEqual([held(f), f.get("agentText").value], [[inUrl("a")], "Look"]);
});

test("Enter right after a paste waits for the image, and the keys of a card are the field's", async (t) => {
  t.mock.timers.enable({ apis: ["Date"] });
  const f = fixture(), text = f.get("agentText");
  let opened;
  f.app.openImage = () => new Promise((resolve) => { opened = resolve; });
  f.say([card()]);
  t.mock.timers.tick(600);
  await paste(f, clipboard(png("a")));
  assert.equal(f.get("agentSend").title, "Send", "and not Stop");
  text.fire("keydown", { key: "Enter" });
  await settle();
  assert.deepEqual(f.posts(), []);
  opened({ width: 10, height: 10 });
  await settle();
  assert.deepEqual(sent(f), [["", [inBody("a")]]]);
  assert.equal(f.posts().length, 1, "the card is not answered by it");
});

test("Enter sends the images that were there then, and nothing when one cannot be read", async () => {
  const f = fixture(), opened = [];
  f.app.openImage = () => new Promise((...settled) => opened.push(settled));
  const fits = { width: 10, height: 10 };
  // One that cannot be read: its question stays in the field.
  await paste(f, clipboard(png("a")));
  await send(f, "What is this?");
  opened.pop()[1](new Error("EncodingError"));
  await settle();
  assert.deepEqual([f.posts(), f.failures.splice(0), f.get("agentText").value], [[], ["This image cannot be read."], "What is this?"]);
  // One that comes after Enter is for the next message, and one that is taken
  // off meanwhile goes with none.
  await paste(f, clipboard(png("b"), png("c")));
  await send(f, "And these?");
  await paste(f, clipboard(png("d")));
  f.get("agentImages").all((node) => node.attributes["aria-label"] === "Remove image 1")[0].fire("click");
  opened.shift()[0](fits);
  opened.shift()[0](fits);
  await settle();
  assert.deepEqual([sent(f), f.failures], [[["And these?", [inBody("c")]]], []]);
  opened.shift()[0](fits);
  await settle();
  assert.deepEqual(held(f), [inUrl("d")]);
});

test("the images of a message are small in the conversation and large with a click", async () => {
  const f = fixture();
  f.say([{ id: 1, kind: "you", text: "Look", pictures: ["p1", "p2"] }, { id: 2, kind: "error", text: "Overloaded" }], { working: false, unread: [{ text: "", pictures: ["p3"] }] });
  const images = f.get("agentLog").all((node) => node.tag === "img").map((node) => node.src);
  assert.deepEqual(images, ["p1", "p2", "p3"].map((id) => `/api/agent/picture/${id}?session_id=s1`));
  f.get("agentLog").all((node) => node.attributes["aria-label"] === "Image 2")[0].fire("click");
  assert.deepEqual(f.calls, ["show Image 2 /api/agent/picture/p2?session_id=s1"]);
  // Those of the field too, and what is tried again has them once more.
  await paste(f, clipboard(png("a")));
  f.get("agentImages").all((node) => node.attributes["aria-label"] === "Image 1")[0].fire("click");
  assert.equal(f.calls.pop(), "show Image 1 " + inUrl("a"));
  f.press("Try again");
  await settle();
  assert.deepEqual(sent(f), [["Look", [inBody("kept"), inBody("kept")]]]);
  assert.deepEqual(held(f), [inUrl("a")], "the field keeps its own");
});

const file = (name, more = {}) => ({ id: "f-" + name, name, size: 12, lines: 2, ...more });
const made = (id, name) => ({ id, kind: "step", text: "Made " + name, stays: true, file: file(name) });
// What a click on a file shows of it, where the file has `text`.
async function shownOf(name, text) {
  const f = fixture();
  f.say([made(1, name)]);
  f.app.request = async (url) => { f.calls.push(url); return { ok: true, text: async () => text }; };
  f.press(name + "12 B");
  await settle();
  assert.deepEqual(f.failures, []);
  assert.deepEqual(f.calls, [`/api/agent/file?session_id=s1&file=f-${name}`]);
  const [of] = f.app.files;
  assert.deepEqual([of.name, of.text, of.url], [name, text, f.calls[0]]);
  return of;
}

test("a file of the agent is a line of its own, which opens it and saves it", async () => {
  const f = fixture();
  f.say([you(1), step(2), step(3), made(4, "report.md"), step(5), step(6), answer(7, 9)], { working: false });
  // It is never one of the steps that fold.
  assert.deepEqual(f.shown(), ["Look 1", "2 stepsStep 2Step 3", "report.md12 BSave", "2 stepsStep 5Step 6", "Answer 7Worked for 9s"]);
  const [save] = f.get("agentLog").all((node) => node.tag === "a");
  assert.deepEqual([save.href, save.download, save.attributes["aria-label"]],
    ["/api/agent/file?session_id=s1&file=f-report.md", "report.md", "Save report.md"]);
  // One that is gone says so.
  f.app.request = async () => ({ ok: false });
  f.press("report.md12 B");
  await settle();
  assert.deepEqual([f.failures, f.app.files], [["This file could not be read."], []]);
});

test("a Markdown file is shown as an answer is, and nothing in it becomes markup", async () => {
  const { shown } = await shownOf("report.md", "# IDOR\n\nSee **#12**: `a`\n\n<img src=//example.com/a>\n\n```json\n{}\n```");
  assert.equal(shown.className, "agent-agent");
  assert.deepEqual(shown.children.map((node) => node.className || node.tag), ["agent-heading", "p", "p", "agent-code is-named"]);
  assert.equal(shown.children[2].textContent, "<img src=//example.com/a>");
  assert.ok(!shown.all((node) => ["img", "a"].includes(node.tag)).length);
  assert.equal(shown.all((node) => node.className === "agent-number")[0].textContent, "#12");
});

// Nobody can see it there: its host would learn what was read here.
test("a Markdown file leaves out a picture of another host, and only that", async () => {
  const source = "One ![The page](https://shop.example.com/logo.png) two\n\n![](//example.com/a)\n\n`![a](https://example.com/b)`\n\n![Shot](#12)";
  const { shown } = await shownOf("report.md", source);
  assert.deepEqual(shown.children.map((node) => node.textContent), ["One  two", "![a](https://example.com/b)", "![Shot](#12)"]);
  // An answer keeps the words: they are what the agent said.
  const f = fixture();
  f.say([you(1), { id: 2, kind: "answer", text: "![The page](https://shop.example.com/logo.png)" }], { working: false });
  assert.match(f.shown()[1], /^!\[The page\]\(https/);
});

test("a table is shown as one, as far as it can be read", async () => {
  const cells = ({ shown }) => shown.all((node) => node.tag === "tr").map((row) => row.children.map((cell) => cell.textContent));
  const quoted = await shownOf("hosts.csv", 'name,"no, te"\r\n"a ""b""","two\nlines"\r\n\r\n,<b>\n"open, to the end');
  assert.deepEqual(cells(quoted), [["name", "no, te"], ['a "b"', "two\nlines"], ["", "<b>"], ["open, to the end"]]);
  assert.deepEqual([quoted.says, quoted.shown.all((node) => node.tag === "th").length], ["3 rows", 2]);
  assert.deepEqual(cells(await shownOf("hosts.TSV", "a,b\tc\n1\t2\n")), [["a,b", "c"], ["1", "2"]]);
  assert.equal((await shownOf("empty.csv", "")).says, "0 rows");
  assert.equal((await shownOf("one.csv", "a\n1")).says, "1 row");

  const long = await shownOf("long.csv", "n\n" + "1\n".repeat(620));
  assert.deepEqual([cells(long).length, long.says], [501, "The first 500 of 620 rows"]);
  // One row can hold as many cells as a file has commas.
  const wide = await shownOf("wide.csv", ",".repeat(300000) + "\n1");
  assert.deepEqual([cells(wide)[0].length, wide.says], [100, "1 row, the first 100 of 300,001 columns"]);
});

test("a page is left to the frame of Render, a drawing is an image, and the rest is text", async () => {
  const page = "<script>alert(1)</script><img src=//example.com/a>";
  for (const name of ["poc.html", "POC.HTM"]) assert.equal((await shownOf(name, page)).shown, null);
  const drawn = (await shownOf("flow.svg", SVG)).shown.all((node) => node.tag === "img");
  assert.deepEqual(drawn.map((node) => node.src), ["data:image/svg+xml;charset=utf-8," + encodeURIComponent(SVG)]);
  const coloured = (await shownOf("a.sql", "select 1")).shown;
  assert.equal(coloured.all((node) => node.tag === "pre")[0].textContent, "select 1\n");
  assert.deepEqual(coloured.all((node) => node.className.startsWith("token-")).map((node) => node.textContent), ["select", "1"]);
  // The window has a button that copies all of it.
  assert.ok(!coloured.all((node) => node.tag === "button").length);
  for (const name of ["app.log", "Dockerfile", "a.svgz"]) {
    const { shown } = await shownOf(name, page);
    assert.equal(shown.textContent, page + "\n");
    assert.ok(!shown.all((node) => ["img", "script"].includes(node.tag) || node.className.startsWith("token-")).length);
  }
});

test("a file of many parts is plain text, which does not hold the window", async () => {
  for (const [name, part] of [["a.md", "**a** "], ["a.js", "return 1\n"], ["a.log", "\n"]]) {
    const { shown } = await shownOf(name, part.repeat(300000));
    assert.equal(shown.textContent, part.repeat(300000));
    assert.deepEqual(shown.children.map((node) => [node.tag, node.children.length]), [["pre", 0]], name);
  }
});

test("Try again sends once, and to the session it was pressed in", async () => {
  const f = fixture(), { request } = f.app, waiting = [];
  f.app.request = async (url, options) => {
    if (!options) await new Promise((resolve) => waiting.push(resolve));
    return request(url, options);
  };
  const failed = [{ id: 1, kind: "you", text: "Look", pictures: ["p1"] }, { id: 2, kind: "error", text: "Overloaded" }];
  f.say(failed, { working: false });
  f.press("Try again");
  f.press("Try again");
  f.controller.show("s2");
  await settle();
  for (const go of waiting) { go(); await settle(); }
  assert.deepEqual(f.posts().map(([, { session_id, text, pictures }]) => [session_id, text, pictures]), [["s1", "Look", [inBody("kept")]]]);
  // An image that is gone is said, and it can be pressed again.
  f.controller.show("s1");
  f.say(failed, { working: false });
  f.app.request = async () => ({ ok: false });
  for (const _ of "12") { f.press("Try again"); await settle(); }
  assert.deepEqual(f.failures, Array(2).fill("An image of this message could not be read."));
});

test("a message that waits holds back no other session", async () => {
  const f = fixture(), { request } = f.app;
  let answer;
  f.app.request = async (url, options) => {
    if (options?.body.includes('"s1"')) await new Promise((resolve) => { answer = resolve; });
    return request(url, options);
  };
  await send(f, "Look");
  await send(f, "Look");
  f.controller.show("s2");
  await send(f, "Hello");
  assert.deepEqual(f.posts().map(([, { session_id, text }]) => [session_id, text]), [["s2", "Hello"]]);
  answer();
  await settle();
  assert.deepEqual(f.posts().map(([, { session_id, text }]) => [session_id, text]), [["s2", "Hello"], ["s1", "Look"]]);
  // Its words are out of its field, and the next ones go.
  f.controller.show("s1");
  assert.equal(f.get("agentText").value, "");
});

test("the arrow up goes past a message that was sent without words", () => {
  const f = fixture(), text = f.get("agentText");
  f.say([["First"], ["", ["p1"]], ["Third"]].map(([text, pictures], id) => ({ id, kind: "you", text, pictures })));
  const press = (key) => { text.fire("keydown", { key }); return text.value; };
  assert.deepEqual(["ArrowUp", "ArrowUp", "ArrowUp", "ArrowDown", "ArrowDown"].map(press), ["Third", "First", "First", "Third", ""]);
});

test("a message without words says which language the person has", async () => {
  const f = fixture();
  f.app.language = "ko-KR";
  await paste(f, clipboard(png("a")));
  await send(f);
  assert.equal(f.posts()[0][1].language, "ko-KR");
});

test("an image goes as it is when it is small enough, and else as the best that is", async () => {
  // What each drawing would weigh: a photograph is small as JPEG alone.
  const drawn = [];
  const open = (width, height, weight) => async () => ({
    width, height,
    draw: async (width, height, type, quality) => {
      drawn.push([width, height, type, quality]);
      return new Blob([Buffer.alloc(weight(width, height, type, quality))], { type });
    },
  });
  const small = png("a", "application/octet-stream");
  assert.equal(await fitImage(small, open(1568, 1000, () => 0)), inUrl("a"), "with the type of its bytes");
  assert.deepEqual(drawn.splice(0), []);
  await fitImage(small, open(3136, 1000, () => 10));
  assert.deepEqual(drawn.splice(0), [[1568, 500, "image/png", undefined]]);
  const heavy = png("a".repeat(500 * 1024));
  const url = await fitImage(heavy, open(1000, 500, (width, height, type, quality) => (type === "image/png" ? 9e5 : 1e6 * quality * width / 1000)));
  assert.match(url, /^data:image\/jpeg;base64,/);
  assert.deepEqual(drawn, [[1000, 500, "image/png", undefined], ...[0.8, 0.7, 0.55, 0.4].map((quality) => [1000, 500, "image/jpeg", quality])]);
  const many = open(50_001, 1000, () => 10);
  await assert.rejects(fitImage(small, many), /^Error: An image can have 50 million pixels at most\.$/);
  // Nothing that is drawn: it ends all the same.
  await assert.rejects(fitImage(heavy, async () => ({ width: 100, height: 100, draw: async () => null })), /cannot be read/);
});

test("an image that would take gigabytes is not decoded", async () => {
  const decoded = [];
  const open = async (blob, most) => {
    class Image {
      naturalWidth = 1000; naturalHeight = 1000;
      set src(url) { setTimeout(() => (blob === "broken" ? this.onerror(new Error("no image")) : this.onload())); }
      async decode() { decoded.push(blob); }
    }
    const { openImage } = loadFunctions(["openImage"], { Image, URL: { createObjectURL: String, revokeObjectURL() {} } });
    const { width, height } = await openImage(blob, most);
    return [width, height];
  };
  assert.deepEqual(await open("over", 999_999), [1000, 1000], "its size is known all the same");
  assert.deepEqual(decoded, []);
  await open("fits", 1_000_000);
  await open("drawing");
  assert.deepEqual(decoded, ["fits", "drawing"]);
  await assert.rejects(open("broken", 1));
});

// The lines of an empty conversation, by what they say.
const starts = (f) => f.get("agentStart").children;
const start = (f, words) => starts(f).find((line) => line.textContent.startsWith(words)).fire("click");

test("an empty conversation offers what fits what is on screen", async () => {
  const f = fixture(), first = () => starts(f)[0].textContent;
  const moved = async () => { f.app.document.fire("click"); await settle(); };
  f.get("agentToggle").fire("click");
  assert.equal(first(), "Open a browser");
  f.app.traffic = true;
  await moved();
  assert.equal(first(), "Explain what this site does");
  f.app.pointedAt = { key: "r1", label: "#12 GET /a", request: 12 };
  await moved();
  assert.equal(first(), "Explain this request");
  // The one that has the focus stays where it is.
  const [line] = starts(f);
  await moved();
  assert.equal(starts(f)[0], line);
  f.get("agentAboutRemove").fire("click");
  assert.equal(first(), "Explain what this site does");
  // A new Replay tab has no request to explain yet.
  f.app.pointedAt = { key: "t1", label: "Replay 1", tab: 1, blank: true };
  await moved();
  assert.equal(first(), "Explain what this site does");
});

test("what can be asked goes with the first message, and is back in a new conversation", () => {
  const f = fixture(), hidden = () => f.get("agentStart").classList.contains("hidden");
  f.get("agentToggle").fire("click");
  assert.equal(hidden(), false);
  f.say([{ id: 1, kind: "you", text: "Hello" }]);
  assert.equal(hidden(), true);
  f.say([], { conversation: "c2", working: false, previous: true });
  assert.equal(hidden(), false);
});

test("a line is written in the field and not sent, in the place of the line before it", async () => {
  const f = fixture(), text = f.get("agentText");
  f.get("agentToggle").fire("click");
  Node.focused = null;
  start(f, "Open a browser");
  await settle();
  assert.deepEqual([text.value, Node.focused, f.posts()], ["Open a browser", text, []]);
  start(f, "Set the Scope to");
  assert.equal(text.value, "Set the Scope to ", "the person goes on from here");
  start(f, "Set the Scope to");
  assert.equal(text.value, "Set the Scope to ");

  // What the person wrote stays, on either side of it.
  text.value += "example.com";
  start(f, "Send a request to");
  assert.equal(text.value, "Send a request to example.com");
  text.value = "First: " + text.value;
  start(f, "Open a browser");
  assert.equal(text.value, "First: Open a browser example.com");
  text.value = "Hello";
  start(f, "Open a browser");
  assert.equal(text.value, "Hello Open a browser");
  start(f, "Set the Scope to");
  assert.equal(text.value, "Hello Set the Scope to ");

  // Another session has its own words, though they are the same.
  f.controller.show("s2");
  text.value = "Set the Scope to ";
  start(f, "Open a browser");
  assert.equal(text.value, "Set the Scope to Open a browser");
  f.controller.show("s1");
  start(f, "Open a browser");
  assert.equal(text.value, "Hello Open a browser ");

  // The same words by the person's own hand, once that was sent.
  f.get("agentForm").fire("submit");
  await settle();
  text.value = "Open a browser";
  start(f, "Set the Scope to");
  assert.equal(text.value, "Open a browser Set the Scope to ");
});

test("an Enter that is held down on a line does not send it", async () => {
  const f = fixture(), text = f.get("agentText");
  f.get("agentToggle").fire("click");
  start(f, "Open a browser");
  assert.ok(text.fire("keydown", { key: "Enter", repeat: true }).prevented);
  await settle();
  assert.deepEqual(f.posts(), []);
  text.fire("keydown", { key: "Enter" });
  await settle();
  assert.equal(f.posts()[0][1].text, "Open a browser");
});

test("a message in a button's words says which language the person has", async () => {
  const f = fixture(), text = f.get("agentText");
  f.app.language = "ko-KR";
  const send = async (words) => { text.value = words; f.get("agentForm").fire("submit"); await settle(); };
  f.get("agentToggle").fire("click");
  start(f, "Set the Scope to");
  await send(text.value + "example.com");
  await send("Hello");
  const sent = { id: 2, kind: "step", text: "Sent GET /a 200", record_id: "r1", tab_id: "t1" };
  f.say([{ id: 1, kind: "you", text: "Hello" }, sent], { working: false });
  f.press("Check other endpoints");
  await settle();
  f.say([{ id: 3, kind: "you", text: "Open a browser" }, { id: 4, kind: "error", text: "Overloaded" }], { working: false });
  f.press("Try again");
  await settle();
  assert.deepEqual(f.posts().map(([, { text, language }]) => [text, language]), [
    ["Set the Scope to example.com", "ko-KR"], ["Hello", undefined], ["Check other endpoints", "ko-KR"], ["Open a browser", "ko-KR"]]);
});

test("whether a session has traffic is read from History, or from the list of sessions before that", () => {
  const agentHasTraffic = (historyPaging, request_count) =>
    loadFunctions(["agentHasTraffic"], { state: { historyPaging, activeSession: { request_count } } }).agentHasTraffic();
  const unread = { querySignature: "", loading: false, total: 0 };
  assert.equal(agentHasTraffic(unread, 0), false);
  assert.equal(agentHasTraffic(unread, 3), true);
  assert.equal(agentHasTraffic({ querySignature: "q", loading: true, total: 0 }, 3), true);
  assert.equal(agentHasTraffic({ querySignature: "q", loading: false, total: 3 }, 0), true);
  assert.equal(agentHasTraffic({ querySignature: "q", loading: false, total: 0 }, 3), false, "History was cleared");
});

test("the page loads the panel before the app", () => {
  assert.ok(html.indexOf('src="/agent.js"') > 0 && html.indexOf('src="/agent.js"') < html.indexOf('src="/app.js"'));
});

test("the conversation has the ring of the other panes", () => {
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  assert.match(html, /id="agentLog"[^>]* tabindex="0"/);
  assert.match(css, /\.agent-log:focus-visible \{\s*outline: 2px solid var\(--point\);\s*outline-offset: -2px;/);
});
