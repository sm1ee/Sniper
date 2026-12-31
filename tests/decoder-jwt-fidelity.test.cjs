// A token edited in Tools > JWT must carry what the operator read and wrote: a
// rounded id tests another account, and a dropped key another token.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const context = vm.createContext({ atob, btoa, TextEncoder, TextDecoder });
for (const file of ["custom-jwt.js", "custom-json.js"]) {
  vm.runInContext(fs.readFileSync(path.join(__dirname, "../web/decoder/lib", file), "utf8"), context);
}
const customjwt = vm.runInContext("customjwt", context);
const b64 = text => Buffer.from(text).toString("base64url");
const read = segment => Buffer.from(segment, "base64url").toString();

const header = '{"alg":"HS256","typ":"JWT"}';
const payload = String.raw`{"uid":1234567890123456789,"v":1.0,"role":"user","role":"a b","2":1e400,"1":"\u00e9 {\"x\" : 1}","none":{},"list":[1,2]}`;
const token = `${b64(header)}.${b64(payload)}.c2ln`;

test("a decoded JWT shows numbers and repeated keys as the token has them", () => {
  assert.equal(customjwt.decode(token), String.raw`{
    "alg": "HS256",
    "typ": "JWT"
}.{
    "uid": 1234567890123456789,
    "v": 1.0,
    "role": "user",
    "role": "a b",
    "2": 1e400,
    "1": "\u00e9 {\"x\" : 1}",
    "none": {},
    "list": [
        1,
        2
    ]
}.c2ln`);
});

test("encoding a decoded JWT gives the same token, and an edit changes nothing else", () => {
  assert.equal(customjwt.encode(customjwt.decode(token)), token);
  const edited = customjwt.encode(customjwt.decode(token).replace('"user"', '"admin"'));
  assert.equal(read(edited.split(".")[1]), payload.replace('"user"', '"admin"'));
});

test("text that is not JSON is still refused", () => {
  assert.equal(customjwt.decode(`${b64(header)}.${b64("{'a':1}")}.c2ln`), "");
  assert.equal(customjwt.encode(`${header}.{"a":01}.c2ln`), "");
  assert.equal(customjwt.encode(`${header}.{"a" 1}.c2ln`), "");
});

test("a WebSocket Replay frame shows its JSON as it was sent", () => {
  const els = { wsFrameDetail: {}, wsReplayFrameResizer: {}, wsFrameDetailPath: {}, wsFrameDetailTitle: {}, wsFrameDetailView: {} };
  const show = (body, more = {}) => {
    const frame = { index: 0, direction: "server_to_client", kind: "text", body, body_size: body.length, ...more };
    loadFunctions(["renderWsFrameDetail", "prettyJsonText"], {
      els,
      getActiveReplayTab: () => ({ type: "websocket", wsSelectedFrameIndex: 0 }),
      getWsReplayFrames: () => [frame],
      formatWsFrameSize: String,
      escapeHtml: String,
      highlightBodyLine: line => line, wrapCodeLine: line => `${line}\n`,
    }).renderWsFrameDetail();
    return els.wsFrameDetailView.innerHTML.slice(0, -1);
  };
  assert.equal(show('{"id":1234567890123456789,"v":1.0,"a":1,"a":2}'),
    '{\n  "id": 1234567890123456789,\n  "v": 1.0,\n  "a": 1,\n  "a": 2\n}');
  assert.equal(show("not json"), "not json");
  assert.equal(show('{"id":1', { preview_truncated: true, body_size: 90000 }), '{"id":1\n\n[preview truncated]');
});
