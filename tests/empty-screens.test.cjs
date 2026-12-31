// An empty screen said only that nothing was there, and nobody new to Sniper
// knew what brings something. Each says it in one sentence, without a second one.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");

const read = (name) => fs.readFileSync(path.join(__dirname, "../web", name), "utf8");

test("the empty Map, Scope, WebSocket, Findings and Overview say what brings something there", () => {
  const source = read("app.js") + read("service-map.js");
  for (const nothing of ["No requests yet", "No hosts yet", "No WebSocket connections yet", "No findings yet"]) {
    const said = [...source.matchAll(new RegExp(`${nothing}([^"<]*)["<]`, "g"))].map(([, more]) => more);
    assert.equal(said.length, 1, nothing);
    assert.match(said[0], /^: [a-z][^.]+\.$/, nothing);
    // What a browser sends by itself is captured too, and is in HTTP alone.
    assert.doesNotMatch(said[0], /each captured request|once a request to it is captured/, nothing);
  }
  // The tile above it can say "3 Requests".
  assert.match(source, />Hosts, notes, scans and findings appear here as you work\.</);
});
