// A HAR file goes from the server to the disk: the page never holds it.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function page(answers) {
  const asked = [], saved = [];
  const c = loadFunctions(["saveAsHar", "saveHistoryAsHar", "requireOkResponse"], {
    URLSearchParams,
    fetch: async (url, { method = "GET" } = {}) => {
      asked.push(`${method} ${url}`);
      return answers.shift();
    },
    readApiErrorMessage: async (response) => response.text,
    saveFile: async (url, name) => { saved.push([url, name]); },
    buildTransactionsPageUrl: () => "/api/transactions-page?limit=200&offset=0&session_id=s1&q=orders&status_classes=5xx",
  });
  return { c, asked, saved };
}

test("what a list shows is saved with its filters, and every row of it", async () => {
  const { c, asked, saved } = page([{ ok: true }]);
  await c.saveHistoryAsHar();
  const url = "/api/transactions-har?session_id=s1&q=orders&status_classes=5xx";
  assert.deepEqual(asked, [`HEAD ${url}`]);
  assert.deepEqual(saved, [[url, undefined]], "the server gives it its name");
});

test("a refusal is told, and is no file", async () => {
  const { c, saved } = page([{ ok: false }, { ok: false, text: "A HAR file has no place for a CONNECT tunnel." }]);
  await assert.rejects(c.saveAsHar(new URLSearchParams({ ids: "r1" })), /no place for a CONNECT tunnel/);
  assert.deepEqual(saved, []);
});
