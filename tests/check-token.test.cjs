const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
require("../web/at-once.js");
require("../web/around.js");
require("../web/other-site.js");
const { fits } = require("../web/check-token.js");

const read = (name) => fs.readFileSync(path.join(__dirname, name), "utf8");

test("it is offered for a GET or HEAD that a JWT signed in", () => {
  // {"alg":"HS256"} and {"sub":"1042"}
  const token = ["eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxMDQyIn0", "c2lnbmVk"].join(".");
  const sent = (value) => ({ method: "GET", status: 200, request: { headers: [{ name: "Host", value: "example.com" }, { name: "Cookie", value }] } });
  for (const [row, is] of [
    [{ method: "GET", status: 200, has_jwt: true }, true], [{ method: "HEAD", status: 204, has_jwt: true }, true],
    [{ method: "GET", status: 200 }, false], [{ method: "POST", status: 200, has_jwt: true }, false],
    [{ method: "GET", status: 401, has_jwt: true }, false], [{ method: "GET", status: 101, has_jwt: true }, false],
    [{ method: "GET", has_jwt: true }, false], [null, false],
    // The record of a Replay tab.
    [sent(`theme=dark; at=${token}`), true], [sent("sid=3f9a8b7c6d5e4f3a2b1c"), false], [sent(token.replace(/c2.*/, "")), false],
  ]) assert.equal(!!fits(row), is, JSON.stringify(row));
});

test("the menu of a request and the one beside Send lead to it", () => {
  const app = read("../web/app.js"), page = read("../web/index.html");
  assert.ok(page.indexOf("/other-site.js") < page.indexOf("/check-token.js") && page.indexOf("/check-token.js") < page.indexOf("/app.js"));
  assert.match(page, /id="checkTokenButton" data-action="check-token"/);
  assert.match(app, /action === "check-token"\) \{\s*SniperCheckToken\.open\(/);
  assert.match(app, /SniperCheckToken\.fits\(sent\) \? \[\{ label: "Check token…"/);
  assert.match(read("../src/api.rs"), /\.route\("\/check-token\.js", script!\("check-token\.js"\)\)/);
});
