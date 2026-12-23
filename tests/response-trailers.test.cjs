// The headers that come after a body: the status of a gRPC call, for one. No
// view of an answer showed them.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const { buildRawResponse } = loadFunctions([
  "buildRawResponse", "buildRawResponseHead", "normalizedHeaders", "renderBody", "readableMessage",
], { TextEncoder, TextDecoder, atob });
const answer = (body, trailers) => ({
  status: 200, response_http_version: "HTTP/2", response_trailers: trailers,
  response: { headers: [{ name: "content-type", value: "text/plain" }], body_preview: body, body_encoding: "utf8" },
});
const head = "HTTP/2 200\ncontent-type: text/plain";
const status = [{ name: "grpc-status", value: "5" }, { name: "grpc-message", value: "no such user" }];

test("trailers stand after the body, and after the head of an answer without one", () => {
  assert.equal(buildRawResponse(answer("hi", status)), `${head}\n\nhi\n\ngrpc-status: 5\ngrpc-message: no such user`);
  assert.equal(buildRawResponse(answer("", status)), `${head}\n\ngrpc-status: 5\ngrpc-message: no such user`);
});

test("an answer without trailers is shown as before", () => {
  assert.equal(buildRawResponse(answer("hi")), `${head}\n\nhi`);
  assert.equal(buildRawResponse(answer("")), head);
});
