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
  "normalizeFuzzerTargetAuthority", "readFuzzerWorkspace", "snapshotFuzzerWorkspace", "cloneEditableRequest",
  "markFuzzerDraftChanged", "clearFuzzerTarget", "updateFuzzerRequestText", "syncSequenceStepFromDom"];
const raw = (host, url = "/") => `GET ${url} HTTP/1.1\nHost: ${host}\n\n`;
const request = (host) => ({ scheme: "https", host, method: "GET", path: "/", headers: [{ name: "Host", value: host }], body: "" });
const elsewhere = { scheme: "https", host: "192.0.2.10", port: "443" };
const place = (target) => target && `${target.scheme}://${target.host}:${target.port}`;

function load(state, cards = [], extra = []) {
  return loadFunctions([...names, ...extra], {
    state, URL, TextEncoder, atob, workspaceLoaded: true, els: {}, getCMView: () => null,
    normalizeFuzzerAttackRecord: (value) => value, fuzzerWorkspaceAttackRecordId: () => null,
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

// A draft as a workspace has it, opened and then edited.
function draft(saved = {}, extra = []) {
  const state = {};
  const c = load(state, [], extra);
  const open = (fuzzer) => Object.assign(state, c.readFuzzerWorkspace(JSON.parse(JSON.stringify(fuzzer))));
  open({ base_request: request("shop.example.com"), source_transaction_id: "row", request_text: raw("shop.example.com"), ...saved });
  return {
    c, state,
    goes: () => place(c.activeFuzzerTargetForRequest(state.fuzzerRequestText)),
    type(text) { c.updateFuzzerRequestText(text, { userEdit: true }); return this.goes(); },
    // What the server is given, by its own rule, and what comes back from it.
    reload() {
      const kept = c.snapshotFuzzerWorkspace(state);
      if (kept.target_request_authority) assert.equal(new URL(kept.target_request_authority).href, new URL(`${kept.base_request.scheme}://${kept.base_request.host}`).href);
      open(kept);
      return this.goes();
    },
  };
}
const transport = ["setFuzzerTransport", "fuzzerTransportState", "renderFuzzerTransport", "fuzzerSetupNode", "fuzzerRequestTextForAction"];
const chosen = { target: elsewhere, target_request_authority: "https://shop.example.com" };
const SHOP = "https://shop.example.com:443", ELSEWHERE = "https://192.0.2.10:443";

test("a Fuzzer draft of a captured request goes where that went, under any Host", () => {
  const d = draft();
  assert.equal(d.type(raw("shop.example.com", "/§1§")), null, "its Host still says it");
  for (const host of ["shop.example.co", "", "other.example.com", "§other§.example.com", "§shop§.example.com"]) d.type(raw(host));
  assert.equal(d.goes(), SHOP);
  assert.equal(d.type(raw("§other§.example.com")), SHOP);
  assert.equal(d.reload(), SHOP);
  assert.equal(d.type(raw("third.example.com")), SHOP);
  assert.equal(d.type(raw("shop.example.com")), null, "and its Host says it again");
  assert.equal(d.type(raw("other.example.com")), SHOP);
  assert.equal(draft(chosen).type(raw("other.example.com")), ELSEWHERE);
});

test("a target that was let go stays off", () => {
  const d = draft({}, transport);
  d.type(raw("other.example.com"));
  d.c.clearFuzzerTarget();
  assert.equal(d.goes(), null);
  assert.equal(d.reload(), null);
  assert.equal(d.type(raw("§third§.example.com")), null, "also after the workspace was read again");
  assert.equal(d.c.setFuzzerTransport("http"), true);
  assert.equal(d.reload(), null);
  assert.equal(d.type(raw("fourth.example.com")), null);
});

test("a Host that is a position alone is tried on the same server", () => {
  const d = draft();
  assert.equal(d.type(raw("§§")), SHOP);
  assert.equal(d.reload(), SHOP);
  assert.equal(d.type(raw("other.example.com")), SHOP);
  assert.equal(d.type(raw("")), SHOP);
  assert.equal(d.reload(), SHOP);
  assert.equal(d.type(raw("not a host")), SHOP, "and so is a Host that is none");
  assert.equal(d.type(raw("other.example.com")), SHOP);
});

test("a draft of the CLI with a marked Host goes to its target", () => {
  const cli = (host, beside) => draft({
    base_request: { ...request("shop.example.com"), host: beside }, source_transaction_id: null, request_text: raw(host),
    target: elsewhere, target_request_authority: `https://${beside}`,
  });
  for (const [host, beside] of [["§h§", "h"], ["§1§:19310", "1:19310"], ["§b\u{fc}cher§.example.com", "b\u{fc}cher.example.com"], ["§§", "192.0.2.10:443"], ["§§:80", "192.0.2.10:443"]]) {
    // An older CLI saved the marks of the Host too, and `beside` is what this one saves.
    for (const saved of [host, beside]) {
      const d = cli(host, saved);
      assert.equal(d.goes(), ELSEWHERE, `${host} beside ${saved}`);
      assert.equal(d.reload(), ELSEWHERE, `${host} beside ${saved}, saved again`);
      assert.doesNotMatch(d.state.fuzzerBaseRequest.host, /§/);
    }
  }
  const none = cli("§h§", "§h§");
  assert.equal(none.type(raw("§other§.example.com")), ELSEWHERE);
});

test("a marked Host that an older CLI took as the target names the servers", () => {
  const d = draft({ base_request: { ...request("h"), host: "§h§" }, source_transaction_id: null, request_text: raw("§h§"),
    target: { scheme: "https", host: "§h§", port: "443" }, target_request_authority: "https://§h§" });
  assert.equal(d.goes(), null);
});

test("a target is used when what it was saved beside cannot be read", () => {
  const d = draft({ ...chosen, target_request_authority: "not a url" });
  assert.equal(d.goes(), ELSEWHERE);
  assert.equal(d.reload(), ELSEWHERE);
});

test("a Fuzzer draft that is written by hand goes to its Host", () => {
  const d = draft({ source_transaction_id: null });
  assert.equal(d.type(raw("other.example.com")), null);
  assert.equal(d.type(raw("§other§.example.com")), null);
});

test("a draft that an older version saved after another Host was typed goes to its server", () => {
  for (const host of ["other.example.com", "§other§.example.com"]) {
    // A target of its own, and none beside a captured request.
    for (const [saved, place] of [[chosen, ELSEWHERE], [{}, SHOP]]) {
      const d = draft({ ...saved, request_text: raw(host) });
      assert.equal(d.goes(), place, host);
      assert.equal(d.reload(), place);
      assert.equal(d.type(raw("third.example.com")), place);
    }
  }
});

test("a whole URL that an older version left beside a target is where the draft goes", () => {
  const url = raw("other.example.com", "https://other.example.com/§1§");
  for (const saved of [chosen, {}]) {
    const d = draft({ ...saved, request_text: url });
    assert.equal(d.goes(), null);
    assert.equal(d.reload(), null);
  }
  const before = draft({ ...chosen, request_text: raw("shop.example.com", "https://shop.example.com/§1§") });
  assert.equal(before.goes(), ELSEWHERE, "it was there when the target was chosen");
});

test("a whole URL that is typed is where a Fuzzer draft goes", () => {
  const d = draft(chosen);
  assert.equal(d.type(raw("shop.example.com", "/§1§")), ELSEWHERE);
  assert.equal(d.type(raw("shop.example.com", "https://shop.example.com/§1§")), null);
  assert.equal(d.type(raw("other.example.com", "https://other.example.com/§1§")), null);
  const row = draft();
  assert.equal(row.type(raw("other.example.com", "https://other.example.com/§1§")), null);
  assert.equal(row.type(raw("other.example.com", "/§1§")), null, "the server before the URL does not come back");
  assert.equal(row.reload(), null);
});

test("another transport keeps the server, on its own port", () => {
  const d = draft({}, transport);
  assert.equal(d.c.setFuzzerTransport("http"), true);
  assert.equal(d.goes(), null);
  assert.equal(d.type(raw("other.example.com")), "http://shop.example.com:80");
});
