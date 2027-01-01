// The Replace editor offers fields only for a rule that exists, saves on Save,
// and lets the On switch save only itself. Synthetic rules only.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions, appSource } = require("./frontend-test-helpers.cjs");

const tick = () => new Promise((resolve) => setImmediate(resolve));
const classes = () => {
  const set = new Set();
  return { add: (name) => set.add(name), remove: (name) => set.delete(name), contains: (name) => set.has(name),
    toggle: (name, on) => (on ? set.add(name) : set.delete(name)) };
};
const rule = (id, extra = {}) => ({ id, enabled: true, description: "", scope: "request", target: "any",
  search: `${id}.example.com`, replace: "bar.example.com", regex: false, case_sensitive: false, ...extra });

function fixture(saved = []) {
  const state = {
    matchReplaceRules: saved.map((item) => ({ ...item })), matchReplaceSavedRules: saved.map((item) => ({ ...item })),
    selectedMatchReplaceRuleId: saved[0]?.id ?? null, matchReplaceDirty: false, matchReplaceDraftVersion: 0,
    activeSession: { id: "session-a" },
  };
  const rows = new Map();
  const row = (id) => rows.get(id) || rows.set(id, { dataset: { id }, classList: classes(), title: "", listeners: {}, addEventListener(name, handler) { this.listeners[name] = handler; } }).get(id);
  const field = (value = "") => ({ value, checked: false, focused: false, focus() { this.focused = true; } });
  const els = {
    matchReplaceTableBody: { innerHTML: "", querySelectorAll: (selector) => ((selector === "tr[data-id]" || selector === ".history-row")
      ? state.matchReplaceRules.map((item) => row(item.id)) : []) },
    matchReplaceEditorHeader: { classList: classes() }, matchReplaceForm: { classList: classes() },
    matchReplaceEditorPath: {}, matchReplaceEditorTitle: {},
    matchReplaceScope: field("request"), matchReplaceTarget: field("any"), matchReplaceSearch: field(),
    matchReplaceReplace: field(), matchReplaceReplaceLabel: {}, matchReplaceReplaceEnabled: { ...field(), checked: true },
    matchReplaceAnnotationNote: field(), matchReplaceAnnotationColor: field(), matchReplaceAnnotation: { open: false },
    matchReplaceRegex: field(), matchReplaceCaseSensitive: field(),
    matchReplaceHost: field(), matchReplacePath: field(), matchReplaceAddress: { open: false },
    saveMatchReplaceRuleButton: { disabled: false, hidden: true }, testMatchReplaceRuleButton: {},
  };
  const requests = [];
  const c = loadFunctions(["renderMatchReplaceRules", "getSelectedMatchReplaceRule", "matchReplaceRuleAddsHeader", "matchReplaceRulePlace", "syncMatchReplaceEditor", "matchReplaceRuleActivity", "setMatchReplaceRuleActivity", "canonicalMatchReplaceRule", "matchReplaceRulesPayload", "matchReplaceRuleActions", "matchReplaceRuleAddress", "matchReplaceRuleTitle", "getMatchReplaceSaveOwner", "beginMatchReplaceWrite", "matchReplaceWriteIsCurrent", "acknowledgeMatchReplaceRules", "finishMatchReplaceWrite",
    "createNewMatchReplaceRule", "updateMatchReplaceSaveState", "matchReplaceRuleUnsaved",
    "untouchedNewMatchReplaceRule", "saveMatchReplaceSwitch", "jsonArray",
    "openReplaceForResponse", "replaceAtInResponse", "hostWithoutPort", "readMatchReplaceRules"], {
    state, els, TextEncoder, HTTP_COLOR_TAG_OPTIONS: new Set(["red", "orange", "yellow", "green", "blue", "purple"]), workspaceStateGeneration: 0, escapeHtml: (value) => String(value).replace(/[&<>"']/g, (ch) => `&#${ch.charCodeAt(0)};`), generateUuid: () => "new-rule",
    currentSessionId: () => "session-a", sessionWritePath: (path) => path,
    requireOkResponse: async () => {}, saveMatchReplaceRules: async () => requests.push("full save"),
    fetch: async (url, options) => {
      requests.push(JSON.parse(options.body));
      return { json: async () => JSON.parse(options.body).rules };
    },
  });
  const edit = (name, value) => { els[name].value = value; c.syncMatchReplaceEditor(); c.updateMatchReplaceSaveState(); };
  return { c, state, els, row, requests, edit };
}

test("with no rule, the editor is empty instead of offering fields", () => {
  const f = fixture();
  f.c.renderMatchReplaceRules();
  assert.equal(f.els.matchReplaceForm.classList.contains("hidden"), true);
  assert.equal(f.els.matchReplaceEditorHeader.classList.contains("hidden"), true);
});

test("Add opens a new rule's fields; Save waits for a search term", () => {
  const f = fixture();
  f.c.createNewMatchReplaceRule();
  assert.equal(f.els.matchReplaceForm.classList.contains("hidden"), false);
  assert.equal(f.els.matchReplaceEditorTitle.textContent, "New rule");
  assert.equal(f.els.saveMatchReplaceRuleButton.disabled, true);
  f.edit("matchReplaceReplace", "bar.example.com");
  assert.equal(f.els.saveMatchReplaceRuleButton.disabled, true, "a rule with no search term matches nothing");
  f.edit("matchReplaceSearch", "foo.example.com");
  assert.equal(f.els.saveMatchReplaceRuleButton.disabled, false);
  assert.equal(f.row("new-rule").classList.contains("unsaved"), true);
});

test("a saved rule's Save stays away until it is changed, and goes again once changed back", () => {
  const f = fixture([rule("a")]);
  f.c.renderMatchReplaceRules();
  assert.equal(f.els.saveMatchReplaceRuleButton.disabled, true);
  assert.equal(f.els.saveMatchReplaceRuleButton.hidden, true);
  f.edit("matchReplaceReplace", "baz.example.com");
  assert.equal(f.els.saveMatchReplaceRuleButton.hidden, false);
  assert.equal(f.els.saveMatchReplaceRuleButton.disabled, false);
  assert.equal(f.row("a").classList.contains("unsaved"), true);
  f.edit("matchReplaceReplace", "bar.example.com");
  assert.equal(f.els.saveMatchReplaceRuleButton.hidden, true);
  assert.equal(f.row("a").classList.contains("unsaved"), false);
});

test("the On switch saves only itself while another rule has unsaved edits", async () => {
  const f = fixture([rule("a"), rule("b")]);
  f.c.renderMatchReplaceRules();
  f.edit("matchReplaceSearch", "draft.example.com");
  f.state.matchReplaceRules[1].enabled = false;
  await f.c.saveMatchReplaceSwitch("b", false);
  assert.equal(f.requests.length, 1);
  const [a, b] = f.requests[0].rules;
  assert.equal(a.search, "a.example.com", "the edit stays a draft");
  assert.equal(b.enabled, false);
  assert.equal(f.state.matchReplaceRules[0].search, "draft.example.com");
  assert.equal(f.state.matchReplaceSavedRules[1].enabled, false);
  f.c.updateMatchReplaceSaveState();
  assert.equal(f.row("a").classList.contains("unsaved"), true);
  assert.equal(f.row("b").classList.contains("unsaved"), false);
});

test("with nothing unsaved, the On switch takes the ordinary save", async () => {
  const f = fixture([rule("a")]);
  f.state.matchReplaceRules[0].enabled = false;
  await f.c.saveMatchReplaceSwitch("a", false);
  assert.deepEqual(f.requests, ["full save"]);
  await tick();
});

test("a button whose state depends on the work can set it once progress has ended", async () => {
  let click;
  const button = { disabled: false, classList: { add() {}, remove() {} }, addEventListener: (_, handler) => { click = handler; } };
  const c = loadFunctions(["onClickWithProgress", "withButtonProgress"], {
    setTimeout, clearTimeout, BUTTON_PROGRESS_DELAY_MS: 180,
  });
  c.onClickWithProgress(button, async () => {}, () => { button.disabled = true; });
  click({});
  await tick();
  assert.equal(button.disabled, true, "nothing is left to save, so Save stays off");
});

test("New header takes the header alone, and Save waits for a name and a value", () => {
  const f = fixture();
  f.c.createNewMatchReplaceRule();
  f.els.matchReplaceRegex.checked = true;
  f.els.matchReplaceReplaceEnabled.checked = false;
  f.edit("matchReplaceSearch", "left over");
  f.edit("matchReplaceTarget", "new_header");
  for (const text of ["", "X-Test", "X Test: 1", ": 1"]) {
    f.edit("matchReplaceReplace", text);
    assert.equal(f.els.saveMatchReplaceRuleButton.disabled, true, text);
  }
  f.edit("matchReplaceReplace", "X-Test: 1");
  assert.equal(f.els.saveMatchReplaceRuleButton.disabled, false);
  const { target, search, replace, regex, enabled } = f.c.matchReplaceRulesPayload(f.state.matchReplaceRules)[0];
  assert.deepEqual({ target, search, replace, regex, enabled },
    { target: "header_name", search: "", replace: "X-Test: 1", regex: false, enabled: true });
});

test("the field for a new header is called so and shows how one is written", () => {
  // It was called "Replace", with a host as its example, and Save stayed off
  // for a value alone without a word.
  const f = fixture();
  f.c.createNewMatchReplaceRule();
  const shown = () => [f.els.matchReplaceReplaceLabel.textContent, f.els.matchReplaceReplace.placeholder];
  assert.deepEqual(shown(), ["Replace", "bar.example.com"]);
  f.edit("matchReplaceTarget", "new_header");
  assert.deepEqual(shown(), ["Header", "X-Test: 1"]);
  f.edit("matchReplaceTarget", "body");
  assert.deepEqual(shown(), ["Replace", "bar.example.com"]);
});

test("a saved rule that adds a header reads as one", () => {
  const f = fixture([rule("a", { target: "header_name", search: "", replace: "X-Test: 1" })]);
  f.c.renderMatchReplaceRules();
  assert.equal(f.els.matchReplaceTarget.value, "new_header");
  assert.equal(f.els.matchReplaceEditorTitle.textContent, "X-Test: 1");
  assert.match(f.els.matchReplaceTableBody.innerHTML, />New request header</);
});

test("a row says where a rule applies in the form's words, and marks how it finds", () => {
  const f = fixture([
    rule("a", { target: "header_value", regex: true, case_sensitive: true }), rule("b", { scope: "response" }),
    rule("c", { target: "path" }), rule("d", { scope: "response", target: "header_name", search: "", replace: "X-Test: 1", case_sensitive: true }),
  ]);
  f.c.renderMatchReplaceRules();
  const html = f.els.matchReplaceTableBody.innerHTML;
  assert.deepEqual([...html.matchAll(/match-replace-edit-rule"[^>]*>([^<]*)</g)].map((match) => match[1]),
    ["Request header value", "Response", "Request path", "New response header"]);
  assert.deepEqual([...html.matchAll(/match-replace-mark" title="([^"]*)"[^>]*>([^<]*)</g)].map((match) => match.slice(1)),
    [["Regex", ".*"], ["Case sensitive", "Aa"]]);
});

// What the HTML standard does to a value: a one-line input drops its line breaks,
// a textarea gives each of them back as a line feed.
function readsAs(input, clean) {
  let value = input.value;
  Object.defineProperty(input, "value", { get: () => value, set: (next) => { value = clean(String(next)); } });
}

test("reading the editor back leaves a rule as it is where nobody edited it", () => {
  const kept = rule("a", { description: "from the CLI", search: "a\nb", replace: "c\r\nd", annotation_note: "x\r\ny" });
  const f = fixture([kept]);
  readsAs(f.els.matchReplaceSearch, (text) => text.replace(/[\r\n]/g, ""));
  readsAs(f.els.matchReplaceReplace, (text) => text.replace(/[\r\n]/g, ""));
  readsAs(f.els.matchReplaceAnnotationNote, (text) => text.replace(/\r\n?/g, "\n"));
  f.c.renderMatchReplaceRules();
  assert.equal(f.els.matchReplaceSearch.value, "ab");
  f.c.syncMatchReplaceEditor();
  assert.deepEqual({ ...f.state.matchReplaceRules[0] }, kept);
  assert.equal(f.state.matchReplaceDirty, false);

  // An edit of one field leaves the others alone.
  f.edit("matchReplaceReplace", "new");
  const [edited] = f.c.matchReplaceRulesPayload(f.state.matchReplaceRules);
  assert.deepEqual({ ...edited }, { ...kept, replace: "new" });
  assert.equal(f.state.matchReplaceDirty, true);
  // A line break is an edit in the note, which can hold one.
  f.edit("matchReplaceAnnotationNote", "x\n\ny");
  assert.equal(f.state.matchReplaceRules[0].annotation_note, "x\n\ny");
});

test("a rule that adds a header keeps what the editor does not show of it", () => {
  const kept = rule("a", { target: "header_name", search: "", replace: "X-A: b", regex: true, case_sensitive: true,
    annotation_note: "note", annotation_color: "red" });
  const f = fixture([kept]);
  f.c.renderMatchReplaceRules();
  assert.equal(f.els.matchReplaceTarget.value, "new_header");
  f.c.syncMatchReplaceEditor();
  assert.deepEqual({ ...f.state.matchReplaceRules[0] }, kept);
  f.edit("matchReplaceReplace", "X-A: c");
  assert.deepEqual({ ...f.c.matchReplaceRulesPayload(f.state.matchReplaceRules)[0] }, { ...kept, replace: "X-A: c" });
});

test("only a new rule with nothing typed in it counts as untouched", () => {
  const f = fixture([rule("a")]);
  assert.equal(f.c.untouchedNewMatchReplaceRule(), null, "a saved rule is never dropped");
  f.c.createNewMatchReplaceRule();
  assert.equal(f.c.untouchedNewMatchReplaceRule()?.id, "new-rule");
  f.edit("matchReplaceSearch", "foo.example.com");
  assert.equal(f.c.untouchedNewMatchReplaceRule(), null);
});

test("Host and path say what a rule is for, and stay folded where it has neither", () => {
  const f = fixture([rule("a"), rule("b", { host_pattern: "<i>.example.com", path_pattern: "/api/me" })]);
  f.c.renderMatchReplaceRules();
  assert.equal(f.els.matchReplaceAddress.open, false);
  const html = f.els.matchReplaceTableBody.innerHTML;
  assert.deepEqual([...html.matchAll(/match-replace-address"[^>]*>([^<]*)</g)].map((match) => match[1]),
    ["&#60;i&#62;.example.com/api/me"]);
  f.edit("matchReplaceHost", " shop.example.com ");
  f.edit("matchReplacePath", "/api/me");
  assert.equal(f.row("a").classList.contains("unsaved"), true);
  const [sent] = f.c.matchReplaceRulesPayload(f.state.matchReplaceRules);
  assert.deepEqual([sent.host_pattern, sent.path_pattern, sent.enabled], ["shop.example.com", "/api/me", true]);
  f.edit("matchReplaceHost", "");
  f.edit("matchReplacePath", "");
  assert.equal(f.row("a").classList.contains("unsaved"), false, "an empty one is any");
  f.state.selectedMatchReplaceRuleId = "b";
  f.c.renderMatchReplaceRules();
  assert.deepEqual([f.els.matchReplaceAddress.open, f.els.matchReplaceHost.value], [true, "<i>.example.com"]);
  // A rule that adds a header can be for one address too.
  f.edit("matchReplaceReplace", "X-Test: 1");
  f.edit("matchReplaceTarget", "new_header");
  assert.equal(f.state.matchReplaceRules[1].path_pattern, "/api/me");
  f.c.createNewMatchReplaceRule();
  f.edit("matchReplaceHost", "shop.example.com");
  assert.equal(f.c.untouchedNewMatchReplaceRule(), null);
});

test("Replace in this response… fills in what stands at the pointer", () => {
  const { replaceAtInResponse } = loadFunctions(["replaceAtInResponse"]);
  const head = "HTTP/1.1 200 OK\nX-Beta: false\n\n";
  const at = (body, mark, selected = "") => {
    const { picks, ...fill } = replaceAtInResponse(head + body, (head + body).indexOf(mark), selected);
    return [fill.search, fill.replace, fill.replace.slice(...picks), fill.regex, fill.target].join(" | ");
  };
  const laidOut = '{\n  "user": {\n    "is_admin": false,\n    "role": "member",\n    "credit": 50,\n    "a.b$c": null\n  }\n}';
  for (const [mark, filled] of [
    ["is_admin", '"is_admin"\\s*:\\s*false | "is_admin":true | true'],
    ["false,", '"is_admin"\\s*:\\s*false | "is_admin":true | true'],
    ["member", '"role"\\s*:\\s*"member" | "role":"member" | member'],
    ["50", '"credit"\\s*:\\s*50\\b | "credit":50 | 50'],
    ["  \"credit", '"credit"\\s*:\\s*50\\b | "credit":50 | 50'],
    ["a.b", '"a\\.b\\$c"\\s*:\\s*null | "a.b$$c":null | null'],
  ]) assert.equal(at(laidOut, mark, "the word"), `${filled} | true | body`, mark);
  // On one line the pair under the pointer counts, and not the first.
  assert.equal(at('{"a":true,"note":"x, \\"b\\": 1","b":false}', '"b":f'), '"b"\\s*:\\s*false | "b":true | true | true | body');
  assert.equal(at('{"a":true,"b":[1,2]}', "2]", "2"), "2 | 2 | 2 | false | body");
  // What is no JSON is taken as it is selected; a selection of more lines is
  // not how the response has them.
  assert.equal(at("<b>Free plan</b>", "Free", "Free plan"), "Free plan | Free plan | Free plan | false | body");
  assert.equal(at("<b>Free plan</b>", "Free", "Free\nplan"), " |  |  | false | body");
  assert.equal(at(laidOut, "0 OK", ""), " |  |  | false | header_value");
  assert.equal(at("", "false", "false"), "false | false | false | false | header_value");
});

test("Replace in this response… opens a rule for that address, not saved yet", () => {
  const f = fixture([rule("a")]);
  f.state.matchReplaceRules[0].replace = "a draft";
  const opened = [];
  Object.assign(f.els.matchReplaceReplace, { setSelectionRange: (...range) => opened.push(range) });
  const c = Object.assign(f.c, { openAgentScreen: (name) => opened.push(name) });
  const text = 'HTTP/1.1 200 OK\n\n{"is_admin": false}';
  c.openReplaceForResponse({ host: "shop.example.com:8443", path: "/api/me?full=1" }, { text, at: text.indexOf("is_admin"), selected: "" });
  assert.deepEqual(opened, ["replace", [11, 15]]);
  const [added, draft] = f.state.matchReplaceRules;
  const { id, description, case_sensitive, ...filled } = added;
  assert.deepEqual({ ...filled }, { enabled: true, scope: "response", target: "body", search: '"is_admin"\\s*:\\s*false',
    replace: '"is_admin":true', regex: true, host_pattern: "shop.example.com", path_pattern: "/api/me" });
  assert.equal(draft.replace, "a draft");
  assert.deepEqual([f.state.matchReplaceDirty, f.els.saveMatchReplaceRuleButton.disabled, f.requests.length], [true, false, 0]);
  // With nothing to fill in, the person says what to look for; an empty new rule is not stacked.
  c.openReplaceForResponse({ host: "shop.example.com", path: "/" }, { text: "", at: 0, selected: "" });
  assert.equal(f.els.matchReplaceSearch.focused, true);
  c.openReplaceForResponse({ host: "shop.example.com", path: "/" }, { text: "", at: 0, selected: "" });
  assert.equal(f.state.matchReplaceRules.filter((item) => !item.search).length, 1);
});

// Only local selection is exercised here: any request/save path fails closed.
function localSelectionFixture(saved) {
  const f = fixture(saved);
  const forbidden = () => { throw new Error("Selection must not save or request"); };
  f.c.fetch = forbidden;
  f.c.saveMatchReplaceRules = forbidden;
  f.c.saveMatchReplaceSwitch = forbidden;
  f.c.renderMatchReplaceRules();
  return f;
}

test("rule controls have escaped payload-free names and native edit buttons", () => {
  const f = localSelectionFixture([
    rule("a", { scope: 'request"<', target: 'body&', search: "private-search", replace: "private-replacement" }),
    rule("b", { annotation_only_enabled: false, annotation_note: "private-note", target: "header_value" }),
  ]);
  const html = f.els.matchReplaceTableBody.innerHTML;
  assert.match(html, /<button type="button" class="match-replace-edit-rule" aria-label="Edit rule 1: Request body&#38;" data-goes-on>Request body&#38;<\/button>/);
  assert.match(html, /aria-label="Enable rule 2: Request header value"/);
  const labels = [...html.matchAll(/aria-label="([^"]*)"/g)].map(m => m[1]);
  assert.equal(labels.length, 4);
  assert.equal(new Set(labels).size, 4);
  assert.ok(labels.every(label => !/private-|a.example.com|b.example.com/.test(label)));
  assert.doesNotMatch(html, /<tr[^>]*(?:tabindex|role)=/);
  const empty = localSelectionFixture([]);
  assert.doesNotMatch(empty.els.matchReplaceTableBody.innerHTML, /match-replace-edit-rule|data-rule-toggle/);
});

test("native rule edit activation selects once then focuses the rendered Find field", () => {
  const f = localSelectionFixture([rule("a"), rule("b")]);
  let renders = 0;
  const render = f.c.renderMatchReplaceRules;
  f.c.renderMatchReplaceRules = () => { renders++; render(); };
  f.els.matchReplaceSearch.focus = () => {
    assert.equal(f.state.selectedMatchReplaceRuleId, "b");
    assert.equal(f.els.matchReplaceSearch.value, "b.example.com");
    assert.equal(renders, 1);
    f.els.matchReplaceSearch.focused = true;
  };
  f.row("b").listeners.click({ target: { closest: selector => selector === ".match-replace-edit-rule" ? {} : null } });
  assert.equal(f.els.matchReplaceSearch.focused, true);
  assert.equal(f.state.matchReplaceDirty, false);
  assert.deepEqual(f.requests, []);
});

test("ordinary rule clicks retain focus behavior and toggle clicks never select", () => {
  const f = localSelectionFixture([rule("a"), rule("b")]);
  f.row("b").listeners.click({ target: { closest: () => null } });
  assert.equal(f.state.selectedMatchReplaceRuleId, "b");
  assert.equal(f.els.matchReplaceSearch.focused, false);
  f.row("a").listeners.click({ target: { closest: selector => selector === ".switch-input" ? {} : null } });
  assert.equal(f.state.selectedMatchReplaceRuleId, "b");
  assert.equal(f.state.matchReplaceDirty, false);
  assert.deepEqual(f.requests, []);
});

test("rule table edit buttons and transparent toggles expose scoped keyboard focus", () => {
  const fs = require("node:fs");
  const path = require("node:path");
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  assert.match(css, /#matchReplaceTableBody \.match-replace-edit-rule:focus-visible\s*\{[^}]*outline: 2px solid var\(--point\);/);
  assert.match(css, /input\.switch-input:focus-visible\s*\{[^}]*outline: 2px solid/);
  assert.doesNotMatch(css, /mini-toggle/, "one switch in the whole app");
});

test("search options sit next to Find before replacement and annotation actions", () => {
  const fs = require("node:fs");
  const path = require("node:path");
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  const form = html.slice(html.indexOf('id="matchReplaceForm"'), html.indexOf('<section class="proxy-panel hidden" id="findingsPanel"'));
  const ordered = ["matchReplaceSearch", "matchReplaceRegex", "matchReplaceCaseSensitive", "matchReplaceReplaceEnabled", "matchReplaceAnnotation"];
  let previous = -1;
  for (const id of ordered) {
    const marker = `id="${id}"`;
    assert.equal(form.split(marker).length - 1, 1, `${id} must remain unique`);
    const index = form.indexOf(marker);
    assert.ok(index > previous, `${id} must follow the prior control`);
    previous = index;
  }
  assert.match(form, /class="match-replace-search-group not-for-a-script"[\s\S]*?<label class="settings-field">\s*<span>Find<\/span>\s*<input id="matchReplaceSearch"/);
  assert.match(form, /class="match-replace-search-options">\s*<label class="settings-toggle">\s*<input id="matchReplaceRegex" type="checkbox" \/>\s*<span>Regex<\/span>\s*<\/label>\s*<label class="settings-toggle">\s*<input id="matchReplaceCaseSensitive" type="checkbox" \/>\s*<span>Case sensitive<\/span>/);
});

test("search options wrap without imposing fixed widths", () => {
  const fs = require("node:fs");
  const path = require("node:path");
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  const options = css.match(/\.match-replace-search-options\s*\{([^}]+)\}/)?.[1];
  assert.ok(options);
  assert.match(options, /display:\s*flex/);
  assert.match(options, /flex-wrap:\s*wrap/);
  assert.doesNotMatch(options, /(?:min-|max-)?width\s*:/);
});


test("the rule editor has eight single-line fields, as tall as every other control", () => {
  const fs = require("node:fs");
  const path = require("node:path");
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  const form = html.slice(html.indexOf('id="matchReplaceForm"'), html.indexOf('<section class="proxy-panel hidden" id="findingsPanel"'));
  const fields = [...form.matchAll(/<(input|select)\b([^>]+)>/g)]
    .filter(([, tag, attrs]) => tag === "select" || /type="text"/.test(attrs))
    .map(([, , attrs]) => attrs.match(/id="([^"]+)"/)[1]);
  assert.deepEqual(fields, ["matchReplaceScope", "matchReplaceTarget", "matchReplaceDescription", "matchReplaceSearch", "matchReplaceReplace",
    "matchReplaceHost", "matchReplacePath", "matchReplaceAnnotationColor"]);
  assert.match(css, /\.settings-field select \{[^}]*min-height: var\(--control-h\);\s*padding: 4px 10px;/);
  assert.match(css, /--control-h: max\(22px, calc\(var\(--ui-root-size\) \+ 14px\)\);/);
});

test("Replace categorical columns scale with text while long-content columns share remaining space", () => {
  const fs = require("node:fs");
  const path = require("node:path");
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  const table = html.match(/<table class="mini-table match-replace-rules-table">([\s\S]*?)<\/table>/)[1];
  const columns = [...table.matchAll(/<col(?: class="([^"]+)")? \/>/g)].map(match => match[1] || "auto");
  assert.deepEqual(columns, ["match-replace-col-on", "match-replace-col-place", "auto", "auto"]);
  assert.doesNotMatch(table, /<th style=/);
  assert.deepEqual([...table.matchAll(/<th(?: title="[^"]+")?>([^<]+)<\/th>/g)].map(match => match[1]), ["On", "Applies to", "Find", "Replace with"]);
  assert.match(css, /#matchReplacePanel \.match-replace-rules-table \{\s*min-width: 0;\s*\}/);
  for (const [name, width] of [["on", "56px"], ["place", "calc(23ch + 24px)"]]) {
    assert.ok(css.includes(`#matchReplacePanel .match-replace-col-${name} { width: ${width}; }`));
  }
  assert.match(appSource, /<td class="text-truncate" title="\$\{escapeHtml\(rule\.search/);
  assert.match(appSource, /<td class="text-truncate" title="\$\{escapeHtml\(matchReplaceRuleActions/);
});

// The form of a script: its code is in an editor, which the fixture stands in for.
function scriptFixture(saved) {
  const f = fixture(saved), code = { text: "" };
  f.els.matchReplaceDescription = { value: "" };
  Object.assign(f.c, { showRuleError: () => {}, getCMView: () => ({ getText: () => code.text }),
    renderRuleCode: (shown) => { f.els.matchReplaceDescription.value = shown.description; if (shown.script) code.text = shown.replace; } });
  const choose = (value) => { f.els.matchReplaceTarget.value = value; f.c.syncMatchReplaceEditor(); f.c.updateMatchReplaceSaveState(); };
  return { ...f, code, choose, shown: () => f.state.matchReplaceRules[0] };
}

test("Target turns a rule into a script, and back into what it was", () => {
  for (const extra of [{ target: "body", regex: true }, { target: "header", search: "(?m)\\z", replace: "X-Test: 1", regex: true }]) {
    const f = scriptFixture([rule(`turned-${extra.target}`, extra)]);
    f.c.renderMatchReplaceRules();
    const target = f.els.matchReplaceTarget.value, fields = [f.els.matchReplaceSearch.value, f.els.matchReplaceReplace.value];
    f.choose("script");
    assert.equal(f.shown().script, true);
    assert.match(f.code.text, /^function onRequest/);
    assert.equal(f.els.saveMatchReplaceRuleButton.disabled, false);
    f.code.text = "function onResponse() {}"; f.c.syncMatchReplaceEditor();
    assert.equal(f.shown().replace, "function onResponse() {}");
    f.choose(target);
    assert.deepEqual([f.els.matchReplaceSearch.value, f.els.matchReplaceReplace.value], fields);
    assert.equal(f.els.saveMatchReplaceRuleButton.disabled, true, "nothing is left to save");
  }
});

test("a script needs code, and a new one that nobody typed in is no edit", () => {
  const f = scriptFixture();
  f.c.createNewMatchReplaceRule();
  f.choose("script");
  assert.ok(f.c.untouchedNewMatchReplaceRule());
  f.code.text = " "; f.c.syncMatchReplaceEditor(); f.c.updateMatchReplaceSaveState();
  assert.equal(f.els.saveMatchReplaceRuleButton.disabled, true);
  assert.equal(f.els.testMatchReplaceRuleButton.disabled, true);
  f.code.text = "function onRequest() {}"; f.c.syncMatchReplaceEditor();
  assert.ok(!f.c.untouchedNewMatchReplaceRule());
});

test("the row of a script has its name in the place of Find and Replace, and where it is used", () => {
  const f = scriptFixture([rule("a", { script: true, search: "", description: "Sign <it>", replace: "function onRequest() {}", used_in: ["proxy", "replay"] }), rule("b")]);
  f.c.renderMatchReplaceRules();
  const [script, other] = f.els.matchReplaceTableBody.innerHTML.split("</tr>");
  assert.match(script, /colspan="2"[^]*>Script<\/span> Sign &#60;it&#62;<\/td>/);
  assert.match(script, />Proxy, Replay<\/small>/);
  assert.doesNotMatch(script, /function onRequest/);
  assert.doesNotMatch(other, /colspan|Proxy/);
});

test("the form of a script has its own fields, and no field of a plain rule", () => {
  const fs = require("node:fs"), path = require("node:path");
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  assert.match(html, /<option value="new_header">New header<\/option>\s*<option value="script">Script<\/option>\s*<\/select>/);
  assert.match(html, /id="saveMatchReplaceRuleButton"[^]{0,200}id="testMatchReplaceRuleButton"[^]{0,200}id="deleteMatchReplaceRuleButton"/);
  assert.match(html, /id="matchReplaceError" role="alert" hidden/);
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  // A footer is a flex row, which the attribute alone would not hide.
  assert.match(css, /\.match-replace-code-box > \.pane-footer\[hidden\]\s*\{\s*display: none;/);
});
