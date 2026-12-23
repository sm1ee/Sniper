// The Findings page looks every second or so. With thousands of findings the
// whole list is megabytes, so a look reads it only when it changed.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture() {
  const server = { revision: 7, lists: 0, listOk: true, during: null };
  const app = { session: "session-a" };
  const c = loadFunctions(["pollFindings"], {
    findingsPolled: "", findingsStateGeneration: 0, findingsLoadPromise: null, findingsLoadSessionId: null,
    currentSessionId: () => app.session, sessionQueryPath: path => path,
    fetch: async () => { await server.during?.(); return { ok: true, json: async () => ({ count: 3, revision: server.revision }) }; },
    loadFindings: async () => { server.lists += 1; return server.listOk ? undefined : false; },
  });
  return { c, server, app };
}

test("a look reads the list again only when it changed", async () => {
  const { c, server } = fixture();
  for (let look = 0; look < 3; look += 1) await c.pollFindings();
  assert.equal(server.lists, 1);
  server.revision = 8;
  await c.pollFindings();
  await c.pollFindings();
  assert.equal(server.lists, 2);
});

test("a list that was not read, or that the window emptied, is read again", async () => {
  const { c, server, app } = fixture();
  server.listOk = false;
  await c.pollFindings();
  server.listOk = true;
  await c.pollFindings();
  assert.equal(server.lists, 2);
  c.findingsStateGeneration += 1;
  await c.pollFindings();
  assert.equal(server.lists, 3);
  app.session = "session-b";
  await c.pollFindings();
  assert.equal(server.lists, 4, "another session's list");
});

test("a list that was being read when the look began does not count as read", async () => {
  const { c, server } = fixture();
  c.findingsLoadPromise = Promise.resolve();
  c.findingsLoadSessionId = "session-a";
  await c.pollFindings();
  c.findingsLoadPromise = null;
  await c.pollFindings();
  await c.pollFindings();
  assert.equal(server.lists, 2);
});

test("a server that gives no revision is read each time, and a session left meanwhile is not", async () => {
  const { c, server, app } = fixture();
  server.revision = undefined;
  await c.pollFindings();
  await c.pollFindings();
  assert.equal(server.lists, 2);
  server.during = () => { app.session = "session-b"; };
  await c.pollFindings();
  assert.equal(server.lists, 2);
});
