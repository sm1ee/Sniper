// The Scope screen's "Block out-of-scope requests", with deferred in-memory
// answers. What the switch does to traffic is in tests/scope_block.rs.
const assert = require("node:assert/strict");
const test = require("node:test");
const { readFileSync } = require("node:fs");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const [page, css] = ["index.html", "styles.css"].map((name) => readFileSync(`${__dirname}/../web/${name}`, "utf8"));

function fixture(runtime) {
  const writes = [], toasts = [];
  const state = { activeSession: { id: "session-a" }, runtime: { scope_patterns: [], excluded_scope_patterns: [], ...runtime } };
  const els = { targetScopeBlock: { checked: false, disabled: false } };
  const c = loadFunctions([
    "renderTargetScopeBlock", "saveTargetScopeBlock", "postRuntimeSettings", "currentSessionId",
    "requireOkResponse", "readApiErrorMessage", "formatStructuredApiErrorMessage",
  ], {
    state, els, console: { error() {} }, showToast: (...args) => toasts.push(args),
    expectedActiveSessionIdForWrite: () => null,
    fetch(path, options) {
      return new Promise((resolve) => writes.push({ path, body: JSON.parse(options.body), resolve }));
    },
  });
  c.renderTargetScopeBlock();
  return { c, state, input: els.targetScopeBlock, writes, toasts };
}
const answer = (status, body) => ({ ok: status < 400, status, headers: { get: () => null }, json: async () => body, text: async () => JSON.stringify(body) });

test("the switch cannot be turned on until a host makes an outside", () => {
  const f = fixture({ block_out_of_scope: true });
  // Saved as on, and with both lists empty it blocks nothing: shown as off.
  assert.deepEqual([f.input.disabled, f.input.checked], [true, false]);
  // The row says why, not a title of a switch that is off.
  assert.match(page, /Block out-of-scope requests <small>Needs a host in or out of scope<\/small>/);
  assert.match(css, /:has\(> #targetScopeBlock:enabled\) small \{\s*display: none/);
  for (const list of ["scope_patterns", "excluded_scope_patterns"]) {
    const set = fixture({ [list]: ["example.com"], block_out_of_scope: true });
    assert.deepEqual([set.input.disabled, set.input.checked], [false, true]);
  }
});

test("the switch saves by itself and comes back when the save fails", async () => {
  const f = fixture({ scope_patterns: ["example.com"], block_out_of_scope: false });
  f.input.checked = true;
  const saved = f.c.saveTargetScopeBlock();
  // Drawn again while the save runs, it holds what was chosen.
  f.c.renderTargetScopeBlock();
  assert.equal(f.input.checked, true);
  assert.deepEqual(f.writes[0].body, { session_id: "session-a", expected_active_session_id: null, block_out_of_scope: true });
  f.writes[0].resolve(answer(200, { scope_patterns: ["example.com"], excluded_scope_patterns: [], block_out_of_scope: true }));
  await saved;
  assert.equal(f.state.runtime.block_out_of_scope, true);
  assert.equal(f.toasts.length, 0);

  f.input.checked = false;
  const failed = f.c.saveTargetScopeBlock();
  f.writes[1].resolve(answer(500, { error: "disk" }));
  await failed;
  assert.equal(f.input.checked, true, "still blocking");
  assert.equal(f.toasts.length, 1);
});

test("an answer for a session no longer shown is left alone", async () => {
  const f = fixture({ scope_patterns: ["example.com"] });
  f.input.checked = true;
  const saved = f.c.saveTargetScopeBlock();
  const shown = { scope_patterns: ["other.test"], excluded_scope_patterns: [], block_out_of_scope: false };
  f.state.activeSession = { id: "session-b" };
  f.state.runtime = shown;
  f.writes[0].resolve(answer(200, { scope_patterns: ["example.com"], block_out_of_scope: true }));
  await saved;
  assert.equal(f.state.runtime, shown);
  assert.equal(f.input.checked, false);
});
