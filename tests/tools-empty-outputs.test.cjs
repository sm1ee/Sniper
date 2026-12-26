// An output row with nothing in it is noise: rows show once they hold a value,
// and one that only repeats the input is named in a line under them.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture(values, { tab = "encode", input = "", key = "", titles = [] } = {}) {
  const node = () => {
    const names = new Set();
    return { classList: { toggle: (n, on) => (on ? names.add(n) : names.delete(n)), contains: (n) => names.has(n) } };
  };
  const rows = values.map((value, index) => Object.assign(node(), {
    querySelector: (selector) => (selector === ".title" ? { textContent: titles[index] || `row ${index}` } : { value }),
  }));
  const elements = { output: { querySelectorAll: () => rows }, "input-value": { value: input }, "input-password": { value: key } };
  const els = { toolsOutputNote: node() };
  const window = { tabs: Object.fromEntries(["encode", "cipher", "hash", "json", "number", "time", "morse"].map((name) => [name, name])), hasher: { tab } };
  const c = loadFunctions(["markEmptyDecoderOutputs", "decoderOutputShows"], { document: { getElementById: (id) => elements[id] }, els, window });
  c.markEmptyDecoderOutputs();
  const note = els.toolsOutputNote;
  return { hidden: rows.map((row) => row.classList.contains("hidden")), note: note.classList.contains("hidden") ? "" : note.textContent };
}

// The library's words for "does not apply" are as empty as an empty output.
test("empty and failed outputs hide and filled ones show", () => {
  assert.deepEqual(fixture(["", "dXNlcg==", "Invalid Base32 input", "NaN"], { input: "user" }),
    { hidden: [true, false, true, true], note: "" });
});

test("an Encode output that repeats the input hides, and a line under the list names it", () => {
  assert.deepEqual(fixture(["user", "dXNlcg==", "user"], { input: "user" }),
    { hidden: [true, false, true], note: "Unchanged: row 0, row 2" });
  assert.deepEqual(fixture(["user"], { input: "user", tab: "hash" }), { hidden: [false], note: "" });
});

test("a cipher asks for its key before it shows a value", () => {
  assert.deepEqual(fixture(["U2FsdGVk"], { tab: "cipher", input: "user" }), { hidden: [true], note: "Enter a key." });
  assert.deepEqual(fixture(["U2FsdGVk"], { tab: "cipher", input: "user", key: "k" }), { hidden: [false], note: "" });
});

// A blank page did not say whether the tool or the input was wrong.
test("a tool without a result says why in its place", () => {
  const note = (tab, input, values, more) => fixture(values, { tab, input, ...more }).note;
  assert.equal(note("json", '{"a":1', ["", ""]), "Not JSON.");
  assert.equal(note("json", '{"a":1', ["", "{}"]), "");
  assert.equal(note("json", "", ["", ""]), "");
  assert.equal(note("number", "12.5", ["NaN", "NaN"]), "Not a whole number.");
  assert.equal(note("time", "soon", ["", ""]), "Not a date or a Unix time.");
  assert.equal(note("morse", "x", [""]), "");
  // Seconds of twelve digits and more are a year that nobody means.
  assert.equal(note("time", "1700000000123", ["55840-11-08"]), "Read as seconds. As milliseconds it is 2023-11-14T22:13:20.123Z.");
  assert.equal(note("time", "1700000000", ["2023-11-14"]), "");
  const cipher = (input, values, key = "k") => note("cipher", input, values, { key, titles: ["AES-256", "AES-256 decrypt"] });
  assert.equal(cipher("U2FsdGVkX1/abc", ["U2Fs", ""]), "This key decrypts it with no cipher here.");
  assert.equal(cipher("U2FsdGVkX1/abc", ["U2Fs", "user"]), "");
  assert.equal(cipher("user", ["U2Fs", ""]), "");
  assert.equal(cipher("U2FsdGVkX1/abc", ["U2Fs", ""], ""), "Enter a key.");
});

test("an output shows unless it is empty or the library's word for not applying", () => {
  const c = loadFunctions(["decoderOutputShows"]);
  for (const value of ["", "NaN", "Parse error", "Out of range", "Invalid IP", "Invalid Base32 input",
    "Error: Calculation failed", "Error during Base58 encoding", null, undefined]) {
    assert.equal(c.decoderOutputShows(value), false, String(value));
  }
  for (const value of ["0", "dXNlcg==", "Strength: Weak", "Errors: 0", "Invalidated cache", 1700000000]) {
    assert.equal(c.decoderOutputShows(value), true, String(value));
  }
});

// Dimming a category that has nothing for this input points at the ones that
// do; the category in use stays open, and an empty input dims nothing.
test("a category with nothing to show for the input is idle, except the one in use", () => {
  const items = new Map();
  const node = () => {
    const names = new Set();
    const button = { disabled: false, attributes: {}, setAttribute(name, value) { this.attributes[name] = value; } };
    return { button, querySelector: () => button,
      classList: { toggle: (n, on) => (on ? names.add(n) : names.delete(n)), contains: (n) => names.has(n) } };
  };
  const inputs = { "input-value": { value: "user=alice" }, "input-password": { value: "" } };
  const document = { getElementById: (id) => inputs[id] || items.get(id) || items.set(id, node()).get(id) };
  const calls = [];
  const element = (tab, value) => ({ tab, calculate: () => { calls.push(tab); if (value instanceof Error) throw value; return value; } });
  const window = {
    tabs: { encode: 1, number: 2, jwt: 3, json: 4 },
    hasher: { tab: 4, elements: {
      a: element(1, "dXNlcg=="), b: element(1, "never computed"),
      c: element(2, "NaN"), d: element(2, new Error("synthetic")),
      e: element(3, ""), f: element(4, ""),
    } },
  };
  const c = loadFunctions(["markIdleDecoderTabs", "decoderOutputShows"], { document, window });
  c.markIdleDecoderTabs();
  const idle = (name) => document.getElementById(name).classList.contains("idle");
  assert.deepEqual(["encode", "number", "jwt", "json"].map(idle), [false, true, true, false]);
  assert.equal(calls.filter((tab) => tab === 1).length, 1, "a category stops at its first output that shows");
  assert.deepEqual(["encode", "number", "jwt", "json"].map(name => document.getElementById(name).button.disabled), [false, true, true, false]);
  assert.deepEqual(["encode", "number", "jwt", "json"].map(name => document.getElementById(name).button.attributes["aria-pressed"]), ["false", "false", "false", "true"]);
  window.hasher.tab = 2;
  c.markIdleDecoderTabs();
  assert.equal(document.getElementById("number").button.disabled, false, "the active category remains available");
  assert.equal(document.getElementById("number").button.attributes["aria-pressed"], "true");
  assert.equal(document.getElementById("json").button.attributes["aria-pressed"], "false");
  inputs["input-value"].value = "";
  c.markIdleDecoderTabs();
  assert.deepEqual(["encode", "number", "jwt", "json"].map(idle), [false, false, false, false]);
  assert.deepEqual(["encode", "number", "jwt", "json"].map(name => document.getElementById(name).button.disabled), [false, false, false, false]);
});

test("category availability uses typed Base64 status without caching speculative results", () => {
  const buttons = new Map();
  const inputs = { "input-value": { value: "TmFO" }, "input-password": { value: "" } };
  const document = { getElementById(id) {
    if (inputs[id]) return inputs[id];
    if (!buttons.has(id)) buttons.set(id, { button: {}, classList: { toggle() {} },
      querySelector() { return this.button; } });
    const item = buttons.get(id);
    item.button.setAttribute = () => {};
    return item;
  } };
  const window = { tabs: { encode: 7, hash: 1 }, hasher: { tab: 1,
    elements: { decode: { tab: 7 } } },
    decoderCalculateResult() {
      return inputs["input-value"].value === "TmFO"
        ? { value: "NaN", success: true }
        : { value: "Invalid Base64 input", success: false };
    },
  };
  const c = loadFunctions(["markIdleDecoderTabs", "decoderOutputShows"], { document, window });
  c.markIdleDecoderTabs();
  assert.equal(buttons.get("encode").button.disabled, false);
  inputs["input-value"].value = "!";
  c.markIdleDecoderTabs();
  assert.equal(buttons.get("encode").button.disabled, true);
  assert.deepEqual(Object.keys(window.hasher.elements.decode), ["tab"]);
});
