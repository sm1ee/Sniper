// Cmd+K: every screen, Replay tab and session by name.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function places(extra = {}) {
  const went = [];
  // A tab's badge is a second node, after its name.
  const tab = (name, dataset, badge) => ({ dataset, firstChild: { textContent: `${name} ` }, textContent: `${name} ${badge || ""}`, click: () => went.push(name) });
  const context = loadFunctions(["goToPlaces", "matchPlaces"], {
    mainTabs: [tab("Scope", { tool: "target" }), tab("Capture", { tool: "proxy" }), tab("Scan", { tool: "templates" })],
    proxyTabs: [tab("HTTP", { proxyTab: "http-history" }), tab("Findings", { proxyTab: "findings" }, "3")],
    els: { scanTabs: [tab("Recon", { scanTool: "recon" })] },
    state: { sessions: [{ id: "here", name: "Here" }, { id: "s1", name: "Web login", group: "Client", overview: "shop.example.com" }] },
    currentSessionId: () => "here",
    getReplayTabVisualOrder: () => [{ id: "r1", label: "1. GET api.example.com" }, { id: "r2", label: "login", group: "auth" }],
    replayTabLabel: (item) => item.label,
    sessionIdentity: (overview) => overview || "",
    openDisplaySettingsModal: () => went.push("settings"),
    openReplayTab: (id) => went.push(id),
    viewSessionById: async (id) => { went.push(id); },
    handleWorkspaceActionError: assert.fail,
    ...extra,
  });
  const all = context.goToPlaces();
  const find = (query) => context.matchPlaces(all, query).map(({ label, rows }) => [label, [...rows].map(({ name }) => name)]);
  const go = (name) => { context.matchPlaces(all, name)[0].rows[0].go(); return went.splice(0); };
  return { all, find, go };
}

test("with nothing typed, all the places are there, but not the session on screen", () => {
  const { all, find } = places();
  assert.deepEqual(JSON.parse(JSON.stringify(find(""))), [
    ["Screens", ["Scope", "HTTP", "Findings", "Recon", "Settings"]],
    ["Replay tabs", ["1. GET api.example.com", "login"]],
    ["Sessions", ["Web login"]],
  ]);
  assert.deepEqual([...all].flatMap(({ rows }) => [...rows].map(({ detail }) => detail)),
    ["", "Capture", "Capture", "Scan", "", "", "auth", "Client · shop.example.com"]);
});

test("each word may be in the name or beside it, and a name that starts with it is first", () => {
  const { find } = places();
  const plain = (value) => JSON.parse(JSON.stringify(value));
  assert.deepEqual(plain(find("  LOGIN ")), [["Replay tabs", ["login"]], ["Sessions", ["Web login"]]]);
  assert.deepEqual(plain(find("client log")), [["Sessions", ["Web login"]]]);
  assert.deepEqual(plain(find("s")), [
    ["Screens", ["Scope", "Settings", "Findings", "Recon"]], ["Replay tabs", []], ["Sessions", ["Web login"]],
  ].filter(([, rows]) => rows.length));
  assert.deepEqual(plain(find("nothing like it")), []);
});

test("a place is gone to as a click on it goes there", () => {
  const { go } = places();
  assert.deepEqual(go("scope"), ["Scope"]);
  assert.deepEqual(go("findings"), ["Capture", "Findings"]);
  assert.deepEqual(go("recon"), ["Scan", "Recon"]);
  assert.deepEqual(go("settings"), ["settings"]);
  assert.deepEqual(go("api"), ["r1"]);
  assert.deepEqual(go("web"), ["s1"]);
});
