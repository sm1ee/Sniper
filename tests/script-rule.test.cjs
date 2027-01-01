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
