// The server lists the rows of a search, and the page places what comes in
// since. Both must find the same, or new requests stay out of the list.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const c = loadFunctions(["summaryQuickSearchFinds"], { formatTimestamp: () => "Jan 01, 2026 00:00:00" });
const found = (rows, query) => rows.filter((row) => c.summaryQuickSearchFinds(row, query.toLowerCase())).length;
const row = (host, overrides) => ({ id: "row", sequence: 1, method: "POST", scheme: "https", host, path: "/api/orders", status: 200,
  content_type: "application/json", response_bytes: 10, started_at: "2026-01-01T00:00:00Z", ...overrides });

// The table of the_quick_search_finds_a_request_by_its_url_or_its_first_line in
// src/store.rs: change the two together.
test("the page finds a request by its URL or its first line as the server does", () => {
  const rows = [row("shop.example.com"), row("example.com:8443")];
  for (const [query, count] of [
    ["https://shop.example.com/api/orders", 1],
    ["http://shop.example.com/API/", 1],
    ["https://shop.example.com", 1],
    ["example.com:8443/api", 1],
    ["example.com/api/orders", 1],
    ["POST /api/orders", 2],
    ["post example.com:8443/api", 1],
    ["POST https://shop.example.com/", 1],
    ["api/orders", 2],
    ["GET /api/orders", 0],
    ["POST /orders", 0],
    ["https://other.example.com/api/orders", 0],
    ["https://", 0],
    ["POST /api/orders HTTP/1.1", 2],
    ["POST https://shop.example.com/api/orders HTTP/2", 1],
    ["/api/orders HTTP/1.1", 2],
    ["GET /api/orders HTTP/1.1", 0],
    ["POST /api/orders HTTP/x", 0],
    ["https://shop.example.com:443/api/orders", 1],
    ["POST https://shop.example.com:443/api/orders HTTP/1.1", 1],
    ["https://shop.example.com:443", 1],
    ["https://example.com:8443/api", 1],
    ["http://shop.example.com:443/api", 0],
  ]) assert.equal(found(rows, query), count, query);
});

// That of the_quick_search_finds_a_request_by_the_host_and_path_its_row_shows.
test("a port that the scheme implies is left out, and found where it is searched", () => {
  const rows = [row("Example.com:443"), row("example.com"), row("example.com:8443")];
  assert.equal(found(rows, "example.com /api/orders"), 2);
  assert.equal(found(rows, "example.com:443"), 1);
  assert.equal(found(rows, "example.com:8443 /api/orders"), 1);
});
