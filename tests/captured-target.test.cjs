// The editors read where a request goes from its Host. A captured one that
// went elsewhere, as curl --connect-to and a tunnel to an address do, was
// sent by the Fuzzer and by an edited Sequence step to the name in Host.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const c = loadFunctions(["draftOfCapturedRequest"], { URL });
const draft = (host, named, scheme = "https") => {
  const headers = named === null ? [] : [{ name: "host", value: named }];
  const { request, target } = c.draftOfCapturedRequest({ scheme, host, method: "GET", path: "/", headers });
  return [request.host, target && `${target.scheme}://${target.host}:${target.port}`];
};

test("a request that went elsewhere than its Host says keeps that as its target", () => {
  assert.deepEqual(draft("192.0.2.10:8443", "shop.example.com"), ["shop.example.com", "https://192.0.2.10:8443"]);
  assert.deepEqual(draft("192.0.2.10", "shop.example.com:8443"), ["shop.example.com:8443", "https://192.0.2.10:443"]);
  assert.deepEqual(draft("[2001:db8::1]", "shop.example.com", "http"), ["shop.example.com", "http://2001:db8::1:80"]);
});

test("one that went where its Host says has no target of its own", () => {
  assert.deepEqual(draft("shop.example.com", "shop.example.com:443"), ["shop.example.com", null]);
  assert.deepEqual(draft("Shop.example.com:80", "shop.example.com", "http"), ["Shop.example.com:80", null]);
  assert.deepEqual(draft("shop.example.com", null), ["shop.example.com", null]);
  assert.deepEqual(draft("shop.example.com", "not a host"), ["shop.example.com", null], "the editor says what is wrong with it");
  for (const named of ["shop.example.com?x", "shop.example.com#x", ":secret@shop.example.com"]) {
    assert.deepEqual(draft("192.0.2.10", named), ["192.0.2.10", null], named);
  }
});

test("the Fuzzer and Sequence take it from a row and from a packet of the Map", async () => {
  const captured = { scheme: "https", host: "192.0.2.10:8443", method: "GET", path: "/", headers: [{ name: "Host", value: "shop.example.com" }], http_version: "HTTP/1.1" };
  const f = loadFunctions(["openFuzzerFromRecord", "openFuzzerFromPacket", "sendRecordToSequence"], {
    URL, workspaceLoaded: true, editableRequestFromRecord: () => captured, invalidateFuzzerRun() {}, isRequestPreviewTruncated: () => false,
    buildEditableRawRequest: () => "GET / HTTP/1.1\nHost: shop.example.com\n\n", packetRequestText: () => "GET / HTTP/1.1\nHost: shop.example.com\n\n",
    clearFuzzerAttackRecord() {}, hideFuzzerDetailPanel() {}, setActiveTool() {}, scheduleWorkspaceStateSave() {}, renderToolPanels() {},
    openFuzzerFromRecordLoader: async (load, isCurrent, apply) => apply(load()), generateUuid: () => "step",
    normalizeReplayHttpVersion: (value) => value, markSequenceDraftDirty() {}, saveCurrentSequence: async () => true,
    state: { sequenceDefinitions: [], editingSequence: { steps: [] } },
  });
  const seen = () => JSON.stringify([f.state.fuzzerBaseRequest.host, f.state.fuzzerTarget, f.state.fuzzerTargetRequestText]);
  const right = JSON.stringify(["shop.example.com", { scheme: "https", host: "192.0.2.10", port: "8443" }, "https://shop.example.com"]);
  f.openFuzzerFromRecord({ id: "row" });
  assert.equal(seen(), right);
  f.state.fuzzerTarget = null;
  await f.openFuzzerFromPacket({ isCurrent: () => true }, captured);
  assert.equal(seen(), right);
  await f.sendRecordToSequence({ id: "row" });
  const [step] = f.state.editingSequence.steps;
  assert.equal(JSON.stringify([step.request.host, step.target]), JSON.stringify(["shop.example.com", { scheme: "https", host: "192.0.2.10", port: "8443" }]));
});
