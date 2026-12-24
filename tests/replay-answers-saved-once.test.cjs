// An answer in Replay can be megabytes, and a workspace holds hundreds. A save
// names the ones that the last save held, and the server fills them in.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource } = require("./frontend-test-helpers.cjs");
const { fixture, plain } = require("./replay-workspace-fixture.cjs");

const uuid = (n) => `10000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const answer = (n, size = 20000) => ({ id: uuid(n), method: "GET", scheme: "https", host: "example.com", path: `/${n}`,
  status: 200, request: { headers: [], body_preview: "" }, response: { headers: [], body_preview: String(n % 10).repeat(size) } });

function setup(...answers) {
  const f = fixture();
  vm.runInContext(appSource.match(/^function boundWorkspaceSnapshotForSave\([^]*?^\}/m)[0], f.context);
  vm.runInContext("var WORKSPACE_SAVE_SAFE_BYTES = 200 * 1024, WORKSPACE_SAVE_RECORD_SAFE_BYTES = 100 * 1024;", f.context);
  const tab = f.tab("one");
  f.seed([tab]);
  let revision = f.state.workspaceRevision;
  const add = (record) => {
    // As a send leaves it: the tab has the answer, and its history a copy.
    tab.responseRecord = record;
    tab.historyEntries.push({ request: tab.baseRequest, requestText: tab.requestText, responseRecord: plain(record) });
    tab.historyIndex = tab.historyEntries.length - 1;
  };
  answers.forEach(add);
  const body = (index = -1) => JSON.parse(f.requests.at(index).options.body);
  return { ...f, tab, add, body,
    async save() {
      f.context.scheduleWorkspaceStateSave();
      const flushing = f.context.flushWorkspaceState();
      await new Promise(setImmediate);
      f.succeed(f.requests.length - 1, { session_id: "session-a", revision: ++revision });
      await flushing;
      return body();
    },
    sent: (saved) => saved.replay.tabs.map((one) => [one, ...one.history_entries]
      .map((holder) => holder.response_record ? `whole ${holder.response_record.path}` : holder.response_record_id ? `id ${holder.response_record_id}` : "none")),
  };
}

test("an answer travels with the first save and only its id with the next", async () => {
  const f = setup(answer(1), answer(2));
  assert.deepEqual(f.sent(await f.save()), [["whole /2", "whole /1", "whole /2"]]);

  f.tab.requestText = "GET /edited HTTP/1.1\r\nHost: example.com\r\n\r\n";
  const second = await f.save();
  assert.deepEqual(f.sent(second), [[`id ${uuid(2)}`, `id ${uuid(1)}`, `id ${uuid(2)}`]]);
  assert.equal(second.replay.tabs[0].request_text, f.tab.requestText);
  assert.ok(f.requests.at(-1).options.body.length < 10000, `${f.requests.at(-1).options.body.length} bytes for one edit`);

  f.add(answer(3));
  assert.deepEqual(f.sent(await f.save()), [["whole /3", `id ${uuid(1)}`, `id ${uuid(2)}`, "whole /3"]], "a new answer is sent whole");
  assert.equal(f.tab.historyEntries[0].responseRecord.path, "/1", "the window keeps its answers");
});

test("an answer that came with the workspace is not sent back", async () => {
  const f = setup();
  vm.runInContext(appSource.match(/^function applyWorkspaceState\([^]*?^\}/m)[0], f.context);
  Object.assign(f.context, { retireFindingActionProgress() {}, cleanupWsReplayTab: async () => {} });
  const stored = f.remote([f.tab], 20);
  stored.replay.tabs[0].history_entries = [{ request_text: "GET /1 HTTP/1.1", response_record: answer(1) }];
  f.context.applyWorkspaceState(plain(stored));
  assert.deepEqual(f.sent(await f.save()), [["none", `id ${uuid(1)}`]]);

  // Nor one that sniper-cli added since.
  const next = plain(stored);
  next.revision = 50;
  next.replay.tabs[0].history_entries.push({ request_text: "GET /2 HTTP/1.1", response_record: answer(2) });
  next.replay.tabs[0].response_record = answer(2);
  await f.adopt(next);
  assert.equal(f.state.workspaceRevision, 50);
  f.context.scheduleWorkspaceStateSave();
  const flushing = f.context.flushWorkspaceState();
  await new Promise(setImmediate);
  assert.deepEqual(f.sent(f.body()), [[`id ${uuid(2)}`, `id ${uuid(1)}`, `id ${uuid(2)}`]]);
  f.succeed(f.requests.length - 1, { session_id: "session-a", revision: 51 });
  await flushing;
});

test("a server that lacks an answer gets the whole workspace once", async () => {
  const f = setup(answer(1));
  await f.save();
  f.tab.notice = "changed";
  f.context.scheduleWorkspaceStateSave();
  const flushing = f.context.flushWorkspaceState();
  await new Promise(setImmediate);
  assert.deepEqual(f.sent(f.body()), [[`id ${uuid(1)}`, `id ${uuid(1)}`]]);
  f.requests.at(-1).resolve({ ok: false, status: 409, json: async () => ({ code: "WORKSPACE_ANSWERS_MISSING", error: "gone" }) });
  await new Promise(setImmediate);
  assert.equal(f.requests.length, 3);
  assert.deepEqual(f.sent(f.body()), [["whole /1", "whole /1"]]);
  f.succeed(2, { session_id: "session-a", revision: 30 });
  await flushing;
  assert.equal(f.state.workspaceRevision, 30);
  assert.deepEqual([f.notices, f.toasts], [[], []], "nobody has to know");
  assert.equal(f.context.workspaceSaveDirty, false);
});

test("an answer that is only named counts for the size limit", async () => {
  // Each of 60 KB stands twice, in the tab and in its history.
  const f = setup(answer(1, 60 * 1024));
  await f.save();
  f.add(answer(2, 60 * 1024));
  const saved = await f.save();
  assert.deepEqual(f.sent(saved), [["whole /2", `id ${uuid(1)}`, "whole /2"]], "180 KB fit in 200");
  f.add(answer(3, 60 * 1024));
  const over = f.sent(await f.save());
  assert.equal(over[0].filter((one) => one !== "none").length, 3, `240 KB do not: ${over}`);
  // What was left out is not on the server, so no later save may name it.
  const next = f.sent(await f.save());
  assert.deepEqual(next[0].map((one) => one === "none"), over[0].map((one) => one === "none"));
});
