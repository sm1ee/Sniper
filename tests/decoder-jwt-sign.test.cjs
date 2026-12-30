// Tools > JWT > Sign gives an edited token a signature the server takes.
const assert = require("node:assert/strict");
const { createHmac } = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const decoder = file => fs.readFileSync(path.join(__dirname, "../web/decoder", file), "utf8");
const context = vm.createContext({ atob, btoa, TextEncoder, TextDecoder });
for (const file of ["lib/cryptojs/components/core-min.js", "lib/cryptojs/components/enc-base64-min.js",
  "lib/cryptojs/rollups/hmac-sha256.js", "lib/cryptojs/rollups/hmac-sha384.js",
  "lib/cryptojs/rollups/hmac-sha512.js", "lib/custom-jwt.js", "lib/custom-json.js"]) {
  vm.runInContext(decoder(file), context);
}
const customjwt = vm.runInContext("customjwt", context);

const b64 = value => Buffer.from(value).toString("base64url");
const token = (alg, key, claims = '{"sub":"7","role":"user"}') => {
  const signed = `${b64(`{"alg":"${alg}"}`)}.${b64(claims)}`;
  return `${signed}.${createHmac(`sha${alg.slice(2)}`, key).update(signed).digest("base64url")}`;
};

test("a token is signed by the algorithm its header names", () => {
  for (const alg of ["HS256", "HS384", "HS512"]) {
    for (const key of ["secret", "비밀 key", "k".repeat(200)]) {
      const old = token(alg, "another key");
      assert.equal(customjwt.sign(old, key), token(alg, key), `${alg} ${key}`);
      assert.equal(customjwt.sign(old.replace(/[^.]*$/, ""), key), token(alg, key), "it had no signature");
    }
  }
});

test("the decoded text is signed as it was edited", () => {
  const edited = customjwt.decode(token("HS256", "x")).replace('"user"', '"admin"');
  assert.equal(customjwt.sign(edited, "secret"), token("HS256", "secret", '{"sub":"7","role":"admin"}'));
});

test("a Base64 key is its bytes", () => {
  const key = Buffer.from([0, 200, 255, 7, 8, 9]);
  assert.equal(customjwt.signBase64(token("HS256", "x"), key.toString("base64")), token("HS256", key));
  for (const text of ["", "secret", "not base64!"]) assert.equal(customjwt.signBase64(token("HS256", "x"), text), "");
});

test("what no key can sign gives nothing", () => {
  for (const alg of ["none", "RS256", "hs256", "constructor"]) {
    assert.equal(customjwt.sign(`${b64(`{"alg":"${alg}"}`)}.${b64("{}")}.c2ln`, "secret"), "", alg);
  }
  for (const value of ["", "plain text", "a.b.c", "{}"]) assert.equal(customjwt.sign(value, "secret"), "", value);
});

// The example in the field read as the key, so that a token signed with none was
// taken for one signed with the example.
test("there is nothing to sign with while the key is empty", () => {
  assert.equal(customjwt.sign(token("HS256", "x"), ""), "");
});

test("the key has a field of its own beside the JWT tools", () => {
  const page = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  assert.match(page, /id="input-key-wrapper" style="display: none;"[^]*?id="input-key"/);
});
