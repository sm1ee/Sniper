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
    fuzzerSelectedRecord: () => state._fuzzerDetailRecord || null,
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

test("Cmd+R and Cmd+I in Access are for the answer that is marked, as its menu says", async () => {
  const start = appSource.indexOf("    // Cmd+R and Cmd+I in Access");
  const end = appSource.indexOf("\n\n", start);
  assert.ok(start > 0 && end > start, "missing shortcut block");
  const opened = [], failed = [], record = (id) => ({ id });
  let marked = "tx-7";
  const c = vm.createContext({
    state: { activeTool: "access" }, accessController: { marked: () => marked }, createRecordClipboardOwner: () => () => true,
    loadTransactionRecordById: async (id) => (id === "gone" ? null : record(id)),
    openTransactionRecordInReplay: (shown) => opened.push(["replay", shown.id]),
    openFuzzerFromRecordLoader: async (load) => opened.push(["fuzzer", (await load()).id]),
    handleSendActionError: (error) => failed.push(error.message),
  });
  vm.runInContext(`function shortcut(event) {${appSource.slice(start, end)}\n}`, c);
  const press = async (key, extra = {}) => {
    const event = { metaKey: true, ctrlKey: false, shiftKey: false, altKey: false, key, prevented: false, preventDefault() { this.prevented = true; }, ...extra };
    c.shortcut(event);
    await new Promise((resolve) => setImmediate(resolve));
    return event.prevented;
  };
  assert.equal(await press("r"), true);
  assert.equal(await press("i"), true);
  assert.deepEqual(opened, [["replay", "tx-7"], ["fuzzer", "tx-7"]]);
  assert.equal(await press("r", { shiftKey: true }), false);
  assert.equal(await press("x"), false);
  marked = "gone";
  await press("r");
  assert.deepEqual(failed, ["The request could not be loaded."]);
  marked = undefined;
  assert.equal(await press("r"), false, "no row is chosen");
  c.state.activeTool = "map";
  marked = "tx-7";
  assert.equal(await press("r"), false);
  assert.equal(opened.length, 2);
});
