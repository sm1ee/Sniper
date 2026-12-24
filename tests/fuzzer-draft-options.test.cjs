// How the Fuzzer sends belongs to a session's draft: it is saved with it, and
// another session does not take it over.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const plain = (value) => JSON.parse(JSON.stringify(value));
const context = loadFunctions(["snapshotFuzzerWorkspace", "readFuzzerWorkspace"], {
  cloneEditableRequest: (value) => value, normalizeFuzzerTargetOverride: (value) => value || null,
  normalizeFuzzerTargetAuthority: (value) => value || null, normalizeFuzzerAttackRecord: () => null,
  fuzzerWorkspaceAttackRecordId: () => null,
});
const chosen = {
  fuzzerAttackType: "battering_ram", fuzzerUrlEncode: false, fuzzerConcurrency: 1,
  fuzzerDelayText: "500-900", fuzzerStopMatchText: "locked", fuzzerStopRegex: true,
};
const pick = (fields) => Object.fromEntries(Object.keys(chosen).map((key) => [key, fields[key]]));

test("a saved draft brings its options back", () => {
  const saved = plain(context.snapshotFuzzerWorkspace({ fuzzerRequestText: "GET / HTTP/1.1", ...chosen }));
  assert.deepEqual(pick(context.readFuzzerWorkspace(saved)), chosen);
});

// An unknown attack type would make an older Sniper set the whole session aside.
test("Pitchfork is saved beside an attack type that an older Sniper knows", () => {
  const saved = plain(context.snapshotFuzzerWorkspace({ ...chosen, fuzzerAttackType: "pitchfork" }));
  assert.deepEqual([saved.options.attack_type, saved.options.pitchfork], ["battering_ram", true]);
  assert.equal(context.readFuzzerWorkspace(saved).fuzzerAttackType, "pitchfork");
  assert.equal("pitchfork" in plain(context.snapshotFuzzerWorkspace(chosen)).options, false);
});

test("a session without saved options starts with the defaults, not with another session's", () => {
  assert.deepEqual(pick(context.readFuzzerWorkspace({})), {
    fuzzerAttackType: "sniper", fuzzerUrlEncode: true, fuzzerConcurrency: 4,
    fuzzerDelayText: "", fuzzerStopMatchText: "", fuzzerStopRegex: false,
  });
});

test("changing an option saves the draft", () => {
  let saves = 0;
  const { finishFuzzerOptionChange } = loadFunctions(["finishFuzzerOptionChange"], {
    state: {}, renderFuzzerSetup() {}, renderFuzzer() {}, scheduleWorkspaceStateSave() { saves += 1; },
  });
  finishFuzzerOptionChange(false);
  assert.equal(saves, 0);
  finishFuzzerOptionChange(true);
  assert.equal(saves, 1);
});
