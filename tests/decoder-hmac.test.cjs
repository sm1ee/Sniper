// Tools > HMAC against Node's, with the scripts of the app in their order.
const assert = require("node:assert/strict");
const { createHmac } = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const web = path.join(__dirname, "../web");
const sources = fs.readFileSync(path.join(web, "app.js"), "utf8")
  .match(/DECODER_SCRIPT_SOURCES = \[[^\]]*\]/)[0].match(/\/decoder\/lib\/cryptojs\/[^"]+/g);

test("an HMAC of SHA-2 is right for a short, a long and no key", () => {
  const context = vm.createContext({});
  for (const source of sources) vm.runInContext(fs.readFileSync(path.join(web, source), "utf8"), context);
  for (const bits of ["224", "256", "384", "512"]) {
    for (const key of ["key", "k".repeat(200), ""]) {
      const got = vm.runInContext(`CryptoJS.HmacSHA${bits}("m".repeat(300), ${JSON.stringify(key)}).toString()`, context);
      const right = createHmac(`sha${bits}`, key).update("m".repeat(300)).digest("hex");
      assert.equal(got, right, `SHA-${bits}, a key of ${key.length}`);
    }
  }
});
