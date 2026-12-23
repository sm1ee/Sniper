// Where a Sequence step and a Fuzzer draft of a captured request go after an
// edit. Production functions over plain objects: nothing is sent.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const names = ["parseFuzzerRequestTemplate", "parseEditableRawRequest", "splitRawHttpMessage",
  "editableRequestBodyLength", "decodedBase64Length", "parseReplayHttpVersionToken", "normalizeReplayHttpVersion",
  "replayHttpVersionFromText", "headerValue", "headerNameEquals", "normalizedHeaders", "validateRawHttpBodyFraming",
  "buildEditableRawRequest", "mergeHeaders", "createDefaultEditableRequest", "httpRequestAuthoritiesEquivalent",
  "normalizeHttpRequestAuthority", "authorityToTargetState", "stripIpv6Brackets", "normalizePortValue",
  "defaultHttpPortForScheme", "normalizeRepeaterTargetInput", "targetStatesEquivalent", "joinAuthority",
  "normalizeFuzzerTargetOverride", "fuzzerRequestAuthorityFromText", "fuzzerAuthorityFromSavedValue",
  "activeFuzzerTargetForRequest", "fuzzerTargetAuthorityFromRequestText", "fuzzerTargetAuthorityFromEditableRequest",
  "markFuzzerDraftChanged", "clearFuzzerTarget", "updateFuzzerRequestText", "syncSequenceStepFromDom"];
const raw = (host, url = "/") => `GET ${url} HTTP/1.1\nHost: ${host}\n\n`;
const request = (host) => ({ scheme: "https", host, method: "GET", path: "/", headers: [{ name: "Host", value: host }], body: "" });
const elsewhere = { scheme: "https", host: "192.0.2.10", port: "443" };
const place = (target) => target && `${target.scheme}://${target.host}:${target.port}`;

function load(state, cards = []) {
  return loadFunctions(names, {
    state, URL, TextEncoder, atob, workspaceLoaded: true,
    document: { getElementById: () => ({ querySelectorAll: () => cards }) },
    renderSequenceStepNotes() {}, scheduleWorkspaceStateSave() {}, renderFuzzer() {}, scheduleFuzzerSetupRender() {},
  });
}

function step(source, target = null) {
  const field = { value: raw("shop.example.com") };
  const card = { querySelector: (selector) => (selector === ".step-request-text" ? field : null), querySelectorAll: () => [] };
  const made = { id: "1", source_transaction_id: source, request: request("shop.example.com"), target, extractions: [] };
  const c = load({ editingSequence: { id: "s", steps: [made] } }, [card]);
  return { made, type(text) { field.value = text; c.syncSequenceStepFromDom(); return place(made.target); } };
}

test("a step of a captured request goes where that went, also under another Host", () => {
  const s = step("row");
  assert.equal(s.type(raw("shop.example.com").replace("Host", "X-A: 1\nHost")), null, "its Host still says it");
  assert.equal(s.type(raw("shop.example.co")), "https://shop.example.com:443");
  assert.equal(s.type(raw("other.example.com")), "https://shop.example.com:443");
  assert.equal(s.made.request.host, "other.example.com");
  assert.equal(step("row", elsewhere).type(raw("other.example.com")), "https://192.0.2.10:443");
});

test("a step that is written by hand has its Host alone to say where it goes", () => {
  assert.equal(step(null).type(raw("other.example.com")), null);
});

test("a whole URL that is typed is where a step goes", () => {
  for (const source of ["row", null]) {
    const s = step(source, elsewhere);
    assert.equal(s.type(raw("shop.example.com", "https://shop.example.com/a")), "https://shop.example.com:443");
    s.made.target = elsewhere;
    assert.equal(s.type(raw("shop.example.com", "https://shop.example.com/b")), "https://192.0.2.10:443", "it was there before");
    assert.equal(s.type(raw("other.example.com", "https://other.example.com/b")), "https://other.example.com:443");
  }
});

function draft(source, target = null) {
  const state = {
    fuzzerBaseRequest: request("shop.example.com"), fuzzerSourceTransactionId: source, fuzzerTarget: target,
    fuzzerTargetRequestText: target && "https://shop.example.com", fuzzerRequestText: raw("shop.example.com"),
  };
  const c = load(state);
  return { c, state, type(text) { c.updateFuzzerRequestText(text, { userEdit: true }); return place(c.activeFuzzerTargetForRequest(text)); } };
}

test("marks in Host try names on the server the captured request went to", () => {
  const d = draft("row");
  assert.equal(d.type(raw("shop.example.com", "/§1§")), null, "its Host still says it");
  assert.equal(d.type(raw("§shop§.example.com")), "https://shop.example.com:443");
  // The other way is there: the target can be taken off, and stays off.
  d.c.clearFuzzerTarget();
  assert.equal(d.type(raw("§shop§.example.com", "/2")), null);
  assert.equal(draft("row", elsewhere).type(raw("§shop§.example.com")), "https://192.0.2.10:443");
  assert.equal(draft(null).type(raw("§shop§.example.com")), null, "written by hand");
});

test("a whole URL that is typed is where a Fuzzer draft goes", () => {
  const d = draft("row", elsewhere);
  assert.equal(d.type(raw("shop.example.com", "/§1§")), "https://192.0.2.10:443");
  assert.equal(d.type(raw("shop.example.com", "https://shop.example.com/§1§")), null);
});
