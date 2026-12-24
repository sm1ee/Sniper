// A large message must not freeze the window: the editor draws and colours what
// is on screen, whether it was on screen when its text came or not.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { openEditor } = require("./editor-view-fixture.cjs");

const large = `HTTP/1.1 200 OK\nContent-Type: text/html\n\n${"<p>twenty characters.</p>\n".repeat(40000)}`; // 1 MB

for (const set of ["setContent", "setContentPreservingSelection"]) {
  test(`${set} draws few lines of a large text in a hidden editor`, () => {
    const page = openEditor();
    page.editor.setContent("GET / HTTP/1.1\nHost: example.com\n\n");
    page.settle();
    page.show(false);
    assert.equal(page.view.inView, false);
    page.editor[set](large);
    page.settle();
    assert.ok(page.drawnLines() < 200, `${page.drawnLines()} lines drawn while hidden`);
    assert.equal(page.view.inView, false, "it is still hidden");
    assert.equal(page.editor.getText(), large);
    page.show(true);
    assert.equal(page.view.inView, true);
    page.scrollTo(140000);
    assert.ok(page.drawnLines() < 200);
    assert.equal(page.view.state.doc.lineAt(page.view.viewport.from).number > 9000, true, "it scrolls once it is shown");
  });
}

const kinds = {
  json: ["application/json", (i) => `  {"id": ${i}, "name": "user ${i}, \\"quoted\\"", "active": true, "score": ${i}.5e3},`],
  js: ["application/javascript", (i) => `function f${i}(a){const x="s${i}";if(a>${i})return x+'it';return null}`],
  html: ["text/html", (i) => `<div class="row" id=r${i}><a href='/item/${i}'>Item ${i}</a><br/><!-- ${i} --></div>`],
  form: ["application/x-www-form-urlencoded", (i) => `&name${i}=value%20${i}&flag${i}`],
  plain: ["text/plain", (i) => `just words, ${i} of them`],
  css: ["text/css", (i) => `a${i}:hover{color:#fff${i % 10}ff;margin:${i}px "x"}`],
};
const message = (kind, count, between) => {
  const [type, line] = kinds[kind];
  return `HTTP/1.1 200 OK\nContent-Type: ${type}\n\n${Array.from({ length: count }, (_value, i) => line(i)).join(between)}`;
};
function marks(set) {
  const found = [];
  for (const cursor = set.iter(); cursor.value; cursor.next()) found.push([cursor.value.spec.class, cursor.from, cursor.to]);
  return found;
}
const drawnMarks = (page) => Array.from(page.view.state.facet(page.context.CM.EditorView.decorations))
  .map((set) => (typeof set === "function" ? set(page.view) : set)).flatMap(marks).filter(([cls]) => cls);
const within = (found, from, to) => found.filter((mark) => mark[1] < to && mark[2] > from);

/** The colours of all of `text`, each body line coloured by itself and as a whole. */
function allColours({ context }, text) {
  const found = [];
  let at = 0, body = false;
  const mode = context.inferBodyHighlightMode(/^content-type: (.*)$/mi.exec(text)[1]);
  text.split("\n").forEach((line, index) => {
    const html = index === 0 ? context.highlightStartLine(line, "response") : body ? context.highlightBodyLine(line, mode) : context.highlightHeaderLine(line);
    if (line) for (const { cls, from, to } of context.extractTokenRanges(html, line)) if (from < to) found.push([cls, at + from, at + to]);
    body ||= !line;
    at += line.length + 1;
  });
  return found;
}

test("a large body is coloured where it is on screen, and as before", () => {
  for (const kind of Object.keys(kinds)) {
    const text = message(kind, 30000, "\n");
    const page = openEditor();
    let lines = 0;
    const { highlightBodyLine } = page.context;
    page.context.highlightBodyLine = (...line) => { lines += 1; return highlightBodyLine(...line); };
    page.editor.setContent(text);
    page.settle();
    assert.ok(lines > 0 && lines < 1000, `${kind}: ${lines} body lines coloured on opening`);
    page.context.highlightBodyLine = highlightBodyLine;
    const all = allColours(page, text);
    for (const top of [0, 200000, 14000, 420000]) {
      page.scrollTo(top);
      const { from, to } = page.view.viewport;
      assert.ok(to - from < text.length / 50, "only a screenful is drawn");
      assert.deepEqual(within(drawnMarks(page), from, to), within(all, from, to), `${kind} at ${top}`);
    }
  }
});

test("a body in one long line has the colours of the whole line in each part", () => {
  // The bundle is real minified code: strings, templates and patterns with quotes.
  const bundle = fs.readFileSync(path.join(__dirname, "../web/codemirror.bundle.js"), "utf8").trim();
  const bodies = Object.keys(kinds).map((kind) => [kind, message(kind, 8000, "")]);
  bodies.push(["bundle", `HTTP/1.1 200 OK\nContent-Type: text/javascript\n\n${bundle}`]);
  assert.ok(!bundle.includes("\n"), "the bundle is one line");
  for (const [kind, text] of bodies) {
    const page = openEditor();
    const { doc } = page.context.CM.EditorState.create({ doc: text });
    const all = allColours(page, text);
    const known = {};
    const parts = [[0, 10000], [120000, 131000], [text.length - 9000, text.length], [60000, 70000], [60500, 71000]];
    for (const [from, to] of parts) {
      const found = marks(page.context.buildHttpDecorations({ state: { doc }, visibleRanges: [{ from, to }] }, known));
      assert.deepEqual(within(found, from, to), within(all, from, to), `${kind} from ${from}`);
      if (!["plain", "css"].includes(kind)) assert.ok(found.length < 6000, `${kind}: ${found.length} marks for one part`);
    }
    const [first, second] = parts;
    const both = marks(page.context.buildHttpDecorations({ state: { doc }, visibleRanges: [first, second].map(([from, to]) => ({ from, to })) }));
    assert.deepEqual(within(both, ...second), within(all, ...second), `${kind}: two parts at once`);
  }
});

test("a hex dump is coloured where it is on screen", () => {
  const page = openEditor({ httpHighlight: false, hexHighlight: true });
  const line = (i) => `${(i * 16).toString(16).padStart(8, "0")}  61 62 63 64 65 66 67 68  69 6a 6b 6c 6d 6e 6f 70  |abcdefghijklmnop|`;
  page.editor.setContent(Array.from({ length: 30000 }, (_value, i) => line(i)).join("\n"));
  page.settle();
  page.scrollTo(200000);
  const { from, to } = page.view.viewport;
  const at = page.view.state.doc.lineAt(from).from;
  const found = drawnMarks(page);
  assert.ok(from > 0 && found.length < 1000);
  assert.deepEqual(found.slice(0, 3), [["tok-hex-offset", at, at + 8], ["tok-hex-bytes", at + 10, at + 59], ["tok-hex-ascii", at + 60, at + line(1).length]]);
  assert.equal(within(found, to - 5, to).length, 1, "to the last line that is drawn");
});

test("the marks of a search, of changes and of a finding stay where they were", () => {
  const text = `HTTP/1.1 200 OK\nContent-Type: application/json\n\n${Array.from({ length: 30000 }, (_value, i) => `{"name": "user ${10000 + i}, x"},`).join("\n")}`;
  const page = openEditor();
  page.editor.setContent(text);
  page.editor.applySearch("user 15000,", { scrollToFirst: false });
  const at = text.indexOf("user 15000,"), line = text.lastIndexOf("\n", at) + 1;
  page.editor.applyChangedLines([[at, at + 5]]);
  page.editor.applyEvidenceRanges([{ from: at, to: at + 4 }]);
  const field = (name) => marks(page.view.state.field(page.context[name])?.decos || page.view.state.field(page.context[name]));
  for (const place of [0, at]) {
    page.view.dispatch({ effects: page.context.CM.EditorView.scrollIntoView(place) });
    assert.deepEqual(field("searchDecoField"), [["tok-search-hit", at, at + 11]]);
    assert.deepEqual(field("changedDecoField"), [["cm-changed-line", line, line]]);
    assert.deepEqual(field("packetEvidenceField"), [["tok-finding-evidence-hit", at, at + 4]]);
  }
  const words = [];
  const walk = (node) => { if (/tok-search-hit/.test(node.className || node.getAttribute?.("class"))) words.push(node.textContent); else node.childNodes.forEach(walk); };
  walk(page.view.contentDOM);
  assert.equal(words.join(""), "user 15000,", "and are drawn there");
});
