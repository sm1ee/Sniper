// The Original view of a response shows what the server sent. A record keeps
// the server's headers and body as original_response and, when Intercept
// changed the status, the server's status as original_status.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const { originalResponseRecord } = loadFunctions(["originalResponseRecord"]);

test("the original view of a response has the status the server sent", () => {
  const record = {
    id: "a",
    status: 200,
    response: { body_preview: "edited" },
    original_response: { body_preview: "Forbidden" },
    original_status: 403,
  };
  const original = originalResponseRecord(record);
  assert.equal(original.status, 403);
  assert.equal(original.response.body_preview, "Forbidden");
  assert.equal(record.status, 200, "the record itself is left as it is");
});

test("a response whose status was not changed keeps the record's status", () => {
  // Match & Replace changes headers and a body and never a status, and a
  // record from an older Sniper has no original_status at all.
  const original = originalResponseRecord({
    id: "b",
    status: 200,
    response: { body_preview: "changed" },
    original_response: { body_preview: "as sent" },
  });
  assert.equal(original.status, 200);
  assert.equal(original.response.body_preview, "as sent");
});
