// Cmd+I sends the request on screen to the Fuzzer wherever a menu names that
// chord. The production shortcut block runs in a VM; nothing is sent.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource } = require("./frontend-test-helpers.cjs");

function fixture(state) {
  const start = appSource.lastIndexOf("\n    if (", appSource.indexOf("      // To the Fuzzer, wherever a menu names the chord."));
  const end = appSource.indexOf("    // Cmd+Shift+F: send to Fuzzer", start);
  assert.ok(start > 0 && end > start, "missing shortcut block");
  const sent = [];
  const run = (name) => (...args) => { sent.push([name, ...args]); return Promise.resolve(true); };
  const c = vm.createContext({
    state, els: { findingsDetailJump: { dataset: {} } }, sent, serviceMapPacketMenuTarget: null,
    fuzzerSelectedTransactionId: () => state._fuzzerDetailRecord?.id || null,
    openFuzzerFromSelection: run("selection"), openFuzzerFromReplay: run("replay"), sendFindingToFuzzer: run("finding"),
    openFuzzerFromRecordLoader: (load) => run("record")(load()), runPacketMenuAction: run("packet"),
    handleSendActionError() {}, handleFindingActionError() {},
  });
  vm.runInContext(`function shortcut(event) {${appSource.slice(start, end)}\n}`, c);
  c.press = (extra = {}) => {
    const event = { metaKey: true, ctrlKey: false, shiftKey: false, altKey: false, key: "i", prevented: false,
      target: { closest: () => null }, preventDefault() { this.prevented = true; }, ...extra };
    c.shortcut(event);
    return event.prevented;
  };
  return c;
}

test("Cmd+I on a finding sends its request to the Fuzzer", () => {
  const c = fixture({ activeTool: "proxy", activeProxyTab: "findings" });
  assert.equal(c.press(), false, "no finding is open");
  c.els.findingsDetailJump.dataset.recordId = "tx-1";
  assert.equal(c.press(), true);
  assert.deepEqual(c.sent, [["finding", "tx-1"]]);
});

test("Cmd+I on a Fuzzer result makes its request the template, but not while typing", () => {
  const record = { id: "tx-1" };
  const c = fixture({ activeTool: "fuzzer", _fuzzerDetailRecord: record });
  assert.equal(c.press({ target: { closest: (list) => (list.includes("#fuzzerRequestCM") ? {} : null) } }), false);
  assert.equal(c.press(), true);
  assert.deepEqual(c.sent, [["record", record]]);
  c.state._fuzzerDetailRecord = null;
  assert.equal(c.press(), false);
});

test("Cmd+I in Map Details sends the shown packet to the Fuzzer", () => {
  const c = fixture({ activeTool: "map" });
  assert.equal(c.press(), false, "no packet is shown");
  const target = { isCurrent: () => true };
  c.serviceMapPacketMenuTarget = target;
  assert.equal(c.press(), true);
  assert.equal(c.press({ shiftKey: true }), false);
  target.isCurrent = () => false;
  assert.equal(c.press(), false);
  assert.deepEqual(c.sent, [["packet", target, "send-to-fuzzer"]]);
});

test("Cmd+I in HTTP history and in Replay is as before", () => {
  const history = fixture({ activeTool: "proxy", activeProxyTab: "http-history", selectedId: "tx-1" });
  assert.equal(history.press(), true);
  const replay = fixture({ activeTool: "replay", activeReplayTabId: "tab-1" });
  assert.equal(replay.press(), true);
  assert.deepEqual([...history.sent, ...replay.sent], [["selection"], ["replay"]]);
});
