// Scope and the Auto scan list keep a host without its port and its path. Where
// one was typed, the field says so.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const web = (file) => fs.readFileSync(path.join(__dirname, "../web", file), "utf8").replace(/\r\n/g, "\n");

function field(value) {
  const note = { hidden: true };
  return { note, value, closest: () => ({ querySelector: () => note }) };
}

test("the note shows for a port that was typed, and for nothing else", () => {
  const { showPortNote } = loadFunctions(["showPortNote"]);
  const shown = (value) => { const target = field(value); showPortNote({ target }); return !target.note.hidden; };
  for (const text of ["127.0.0.1:18080", "api.example.com\n*.example.com:8443", "https://example.com:8443/a?b=1",
    "a.example.com, b.example.com:81", "[::1]:8080", "//example.com:80", "https://user:pw@example.com:8443/"]) {
    assert.equal(shown(text), true, text);
  }
  for (const text of ["", "127.0.0.1", "*.example.com", "::1", "fe80::1", "[::1]",
    "https://user:123@example.com/", "https://example.com/", "example.com/*", "/admin", "192.0.2.0/24", "[2001:db8::]/32"]) {
    assert.equal(shown(text), false, text);
  }
});

test("a path that was typed is said as a port is", () => {
  const { showPortNote } = loadFunctions(["showPortNote"]);
  const said = (value) => { const target = field(value); showPortNote({ target }); return !target.note.hidden && target.note.textContent; };
  const [port, way, both] = ["port", "path", "port and path"].map((what) => `Every ${what} of the host is covered.`);
  for (const [text, note] of [
    ["https://example.com/admin", way], ["example.com/api/*", way], ["a.example.com\n*.example.com/shop", way], ["example.com/?id=7", way],
    ["https://example.com/a:1", way], ["https://example.com/?to=b.example.com:81", way], ["http://192.0.2.1/24", way],
    ["127.0.0.1:18080", port], ["https://example.com:8443/", port],
    ["https://example.com:8443/admin", both], ["a.example.com:81, b.example.com/x", both],
  ]) assert.equal(said(text), note, text);
});

test("the note stays beside the entry that was kept, until the field is edited", () => {
  const { showPortNote } = loadFunctions(["showPortNote"]);
  const target = field("127.0.0.1:18080");
  showPortNote({ target });
  target.value = "127.0.0.1"; // a save puts back what it kept, which is no input
  assert.equal(target.note.hidden, false);
  showPortNote({ target });
  assert.equal(target.note.hidden, true);
});

test("another session starts without the note", () => {
  const note = { hidden: false };
  const c = loadFunctions(["hidePortNotes"], { document: { querySelectorAll: () => [note] } });
  c.hidePortNotes();
  assert.equal(note.hidden, true);
  const reset = web("app.js").split("\nfunction resetSessionScopedUiState() {")[1].split("\n}\n")[0];
  assert.match(reset, /\n  hidePortNotes\(\);\n/);
});

test("an input with no note, and one outside a label, are left alone", () => {
  const { showPortNote } = loadFunctions(["showPortNote"]);
  showPortNote({ target: { value: "127.0.0.1:80", closest: () => null } });
  showPortNote({ target: { value: "127.0.0.1:80", closest: () => ({ querySelector: () => null }) } });
  showPortNote({ target: {} });
});

test("the fields that take hosts carry the note, hidden", () => {
  const html = web("index.html");
  for (const id of ["targetScopeEditor", "targetScopeExcludeEditor", "templatesAutoHosts"]) {
    const label = html.slice(html.indexOf(`<textarea id="${id}"`)).split("</label>")[0];
    assert.match(label, /<small [^>]*data-port-note hidden>Every port of the host is covered\.<\/small>/, id);
  }
  assert.match(web("app.js"), /document\.addEventListener\("input", showPortNote\)/);
});

// Connect elsewhere keeps the host alone too, so a second entry for another port
// of it never counted. The server beside it has a port of its own.
test("the host of Connect elsewhere carries the note, and its server does not", () => {
  const { connectElsewhereRow } = loadFunctions(["connectElsewhereRow"], { escapeHtml: (text) => text });
  const row = connectElsewhereRow({ host: "app.example.com", server: "127.0.0.1:8443" });
  const [label] = row.match(/<label>[^]*?<\/label>/);
  assert.match(label, /<input value="app\.example\.com"[^]*<small data-port-note hidden>Every port of the host is covered\.<\/small>/);
  assert.equal(row.split("<input").length, 3);
  assert.doesNotMatch(label, /aria-label="Server"/);
});

// "All hosts" says what an empty field means, so an example beside it read as a host left out.
test("each empty scope field says what empty means", () => {
  const html = web("index.html");
  for (const [id, says] of [["targetScopeEditor", "All hosts"], ["targetScopeExcludeEditor", "None"]]) {
    assert.ok(html.includes(`<textarea id="${id}" rows="4" placeholder="${says}"></textarea>`), id);
  }
});
