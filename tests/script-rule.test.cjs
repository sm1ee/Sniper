// A Replace rule that is a script, and where a rule is used. Synthetic rules only.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

// As the server writes such a rule: off in every field that an older version reads.
const written = (extra = {}) => ({ id: "a", enabled: false, description: "", scope: "request", target: "any",
  search: "", replace: "function onRequest() {}", regex: false, case_sensitive: false, script: true,
  placed_enabled: true, ...extra });
const c = loadFunctions(["readMatchReplaceRules", "jsonArray", "setMatchReplaceRuleActivity", "matchReplaceRuleActivity", "matchReplaceRulesPayload", "canonicalMatchReplaceRule", "matchReplaceRuleUnsaved"], {
  TextEncoder, HTTP_COLOR_TAG_OPTIONS: new Set(), state: { matchReplaceSavedRules: [] },
});
const plain = (value) => JSON.parse(JSON.stringify(value));

test("a rule that is a script, or is for some places alone, shows whether it is on", () => {
  const plainRule = { script: undefined, search: "a", replace: "b", used_in: ["proxy"] };
  for (const [extra, on] of [
    [{}, true], [{ placed_enabled: false }, false],
    [{ host_pattern: "example.com", path_pattern: "", conditional_enabled: false }, true],
    [plainRule, true],
    [{ ...plainRule, annotation_only_enabled: false }, true],
  ]) {
    const [rule] = c.readMatchReplaceRules([written(extra)]);
    assert.equal(c.matchReplaceRuleActivity(rule), on);
    // What is sent back says so itself: one that came back unread would win.
    c.setMatchReplaceRuleActivity(rule, false);
    const [sent] = c.matchReplaceRulesPayload([rule]);
    assert.equal("placed_enabled" in sent || "conditional_enabled" in sent, false);
    assert.equal(sent.annotation_only_enabled ?? sent.enabled, false);
  }
});

test("a save keeps each field that the window does not know", () => {
  const [rule] = c.readMatchReplaceRules([written({ used_in: ["proxy", "replay"], of_a_later_version: 7 })]);
  const [sent] = c.matchReplaceRulesPayload([rule]);
  assert.equal(sent.of_a_later_version, 7);
  assert.equal(sent.script, true);
  assert.deepEqual(plain(sent.used_in), ["proxy", "replay"]);
});

test("a change of the places alone is unsaved, and the same ones are not", () => {
  const [rule] = c.readMatchReplaceRules([written({ used_in: ["proxy", "replay"] })]);
  const again = { ...rule, used_in: [...rule.used_in] };
  assert.equal(c.matchReplaceRuleUnsaved(again, [rule]), false);
  assert.equal(c.matchReplaceRuleUnsaved({ ...rule, used_in: ["proxy"] }, [rule]), true);
  assert.equal(c.matchReplaceRuleUnsaved({ ...rule, used_in: null }, [rule]), true);
  assert.equal(c.matchReplaceRuleUnsaved({ ...rule, script: null }, [rule]), true);
  // All four are everywhere, which the server writes as nothing.
  assert.equal(c.matchReplaceRuleUnsaved({ ...rule, used_in: ["proxy", "replay", "fuzzer", "checks"] }, [{ ...rule, used_in: null }]), false);
});

const script = require("../web/script-rule.js");
const plainRule = (extra = {}) => ({ id: "p", enabled: true, description: "", scope: "response", target: "body",
  search: "alice", replace: "bob", regex: true, case_sensitive: true, ...extra });

test("a rule that becomes a script has its Find and Replace again on the way back, and the script its code", () => {
  const rule = plainRule({ id: "turn" }), before = { ...rule };
  Object.assign(rule, script.turned(rule, true));
  assert.equal(rule.script, true);
  assert.equal(rule.replace, script.STARTER);
  assert.deepEqual([rule.target, rule.search, rule.regex, rule.case_sensitive], ["any", "", false, false]);
  assert.deepEqual(rule.used_in, ["proxy", "replay", "fuzzer"], "the checks judge what a script wrote");
  rule.replace = "function onRequest() {}";
  Object.assign(rule, script.turned(rule, false));
  for (const field of ["scope", "target", "search", "replace", "regex", "case_sensitive", "enabled"]) assert.equal(rule[field], before[field], field);
  assert.equal(rule.script, null);
  assert.equal(rule.used_in, null);
  Object.assign(rule, script.turned(rule, true));
  assert.equal(rule.replace, "function onRequest() {}");
});

test("a saved script that becomes a plain rule leaves no code in Replace", () => {
  const next = script.turned(written({ id: "saved", enabled: true }), false);
  assert.deepEqual([next.script, next.replace, next.search], [null, "", ""]);
});

test("the turn of a rule leaves it on or off, also one that only marks", () => {
  for (const on of [true, false]) {
    const rule = plainRule({ id: `marks-${on}`, enabled: false, annotation_only_enabled: on });
    Object.assign(rule, script.turned(rule, true));
    assert.deepEqual([rule.enabled, rule.annotation_only_enabled], [on, null], "a script has no such mode");
    // It was switched while it was a script.
    rule.enabled = !on;
    Object.assign(rule, script.turned(rule, false));
    assert.deepEqual([rule.enabled, rule.annotation_only_enabled], [false, !on]);
  }
});

test("the places that the person chose stay when the rule becomes a script", () => {
  const rule = plainRule({ id: "chosen" });
  rule.used_in = script.choose(rule, "replay", false);
  rule.used_in = script.choose(rule, "replay", true);
  assert.equal(rule.used_in, null, "all four are everywhere, which is nothing");
  assert.equal(script.turned(rule, true).used_in, null);
});

test("the last place stays", () => {
  const rule = plainRule({ id: "last", used_in: ["checks"] });
  assert.deepEqual(script.choose(rule, "checks", false), ["checks"]);
  assert.deepEqual(script.choose(rule, "proxy", true), ["proxy", "checks"], "in the order of the ticks");
});

test("a row says which messages a script is for, and its name or first line", () => {
  for (const [code, line] of [
    [script.STARTER, "Request"],
    ["function onResponse(r) {}", "Response"],
    ["const onRequest = (r) => {};\nasync function onResponse (r) {}", "Request and response"],
    ["// function onResponse() {}\nfunction onRequest() {}", "Request"],
    ["", "Request"],
  ]) assert.equal(script.messagesLine(code), line, code);
  const rule = written({ replace: "\n  // Sign\nfunction onRequest() {}" });
  assert.equal(script.nameOf(rule), "// Sign");
  assert.equal(script.nameOf({ ...rule, description: " Sign the body " }), "Sign the body");
});

test("a refusal is told without the server's name for the rule, with the line that it is about", () => {
  for (const [message, rule, number, line, text] of [
    ["Replace rule Sign: line 7: SyntaxError: unexpected token", { description: "Sign" }, 1, 7, "SyntaxError: unexpected token"],
    ["Replace rule 2: it has no function onRequest and none onResponse", {}, 2, 0, "It has no function onRequest and none onResponse"],
    ["Replace rule 2 has invalid regex: regex parse error:\n    (a\n    ^\nerror: unclosed group", {}, 2, 0, "Invalid regex: unclosed group"],
    // Another rule of the list, which is not on screen.
    ["Replace rule 3: line 1: no", {}, 2, 0, "Rule 3: line 1: no"],
    ["No more than 20 scripts can be on in a session", {}, 1, 0, "No more than 20 scripts can be on in a session"],
  ]) assert.deepEqual(script.refusal(message, rule, number), { line, text });
});

const row = { number: 12, method: "GET", host: "example.com", path: "/api/me", http_version: "HTTP/1.1" };
const app = { requestText: (m) => `${m.path}\r\n\r\n${m.body}`, responseText: (m) => `${m.status}\n\n${m.body}`,
  pretty: (text) => text.replace(/\{(.*)\}/, (all) => JSON.stringify(JSON.parse(all), null, 1)) };
const tested = (extra) => ({ row, request: { before: { path: "/", body: "" }, after: { path: "/", body: "" } },
  response: { before: { status: 200, body: '{"a":1,"b":2}' }, after: { status: 200, body: '{"a":1,"b":2}' } },
  answered: null, notes: [], error: null, output: [], ...extra });

test("a test shows the message that changed, JSON line by line", () => {
  const view = script.testView(tested({ response: { before: { status: 200, body: '{"a":1,"b":2}' }, after: { status: 200, body: '{"a":1,"b":3}' } } }), app);
  assert.equal(view.title, "Test on GET example.com/api/me #12");
  assert.equal(view.first, "response");
  assert.equal(view.says, "");
  assert.deepEqual(view.response, ['200\n\n{\n "a": 1,\n "b": 2\n}', '200\n\n{\n "a": 1,\n "b": 3\n}']);
  assert.deepEqual(view.request, ["/\n\n", "/\n\n"]);
});

test("a test of a change that only the spaces of JSON show has the text as it is", () => {
  const view = script.testView(tested({ response: { before: { status: 200, body: '{"a":1}' }, after: { status: 200, body: '{ "a": 1 }' } } }), app);
  assert.deepEqual(view.response, ['200\n\n{"a":1}', '200\n\n{ "a": 1 }']);
});

test("a test tells in words what no message shows", () => {
  assert.equal(script.testView(tested(), app).says, "Nothing changes");
  const failed = script.testView(tested({ error: "line 3: Error: no" }), app);
  assert.deepEqual([failed.says, failed.error], ["", { line: 3, text: "Error: no" }]);
  const answered = script.testView(tested({ answered: "reply", response: { before: null, after: { status: 204, body: "" } } }), app);
  assert.equal(answered.says, "Answered by the rule: nothing is sent");
  assert.deepEqual([answered.first, answered.response[0]], ["response", null]);
  // "Nothing changes" alone read as if the script had looked at the answer.
  const note = "Sign did not run on the response: it was passed on as it arrived.";
  assert.deepEqual(script.testView(tested({ notes: [note] }), app).notes, [note]);
  const dropped = script.testView(tested({ answered: "drop", response: null }), app);
  assert.equal(dropped.says, "Dropped by the rule: nothing is sent");
  assert.equal(dropped.response[0], "No response: the rule dropped the request.");
});

// The server counts a rule without a name by its place in the list that it was sent.
test("a refused test of a rule is told as that of the rule on screen, wherever it stands", async () => {
  const sent = [], place = { dataset: {} }, rules = ["a", "b", "c"].map((id) => plainRule({ id, search: "(" }));
  const f = loadFunctions(["testMatchReplaceRule", "showRuleError", "getSelectedMatchReplaceRule", "matchReplaceRulesPayload", "jsonArray", "canonicalMatchReplaceRule", "matchReplaceRuleActivity", "setMatchReplaceRuleActivity"], {
    TextEncoder, HTTP_COLOR_TAG_OPTIONS: new Set(), els: { matchReplaceError: place }, syncMatchReplaceEditor: () => {},
    state: { matchReplaceRules: rules, selectedMatchReplaceRuleId: "c", selectedId: "row", matchReplaceDraftVersion: 1, activeTool: "proxy" },
    currentSessionId: () => "s", fetch: async (_, { body }) => sent.push(JSON.parse(body)), putRuleError: (at, said) => { at.said = said.text; },
    requireOkResponse: async () => { throw new Error("Replace rule 1 has invalid regex: regex parse error:\n    (\n    ^\nerror: unclosed group"); },
  });
  await f.testMatchReplaceRule();
  assert.deepEqual([sent.length, sent[0].rule.id, sent[0].request, sent[0].or_newest], [1, "c", "row", true]);
  assert.deepEqual([place.said, place.hidden], ["Invalid regex: unclosed group", false]);
});
