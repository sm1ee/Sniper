// Reproducible JS performance benchmarks for Pillar 1.
// Run with: node tests/perf-benchmarks.cjs
const { performance } = require("node:perf_hooks");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const severities = ["critical", "high", "medium", "low", "info"];
const categories = ["header", "cookie", "disclosure", "cors", "csp", "jwt", "known_cve"];
const hosts = ["api.example.com", "cdn.example.com", "admin.example.com", "other.test", "telemetry.example.com"];

const findingsData = Array.from({ length: 5000 }, (_, i) => ({
  id: `f-${i}`,
  record_id: `r-${i}`,
  severity: severities[i % severities.length],
  category: categories[i % categories.length],
  title: `Finding title ${i}`,
  host: hosts[i % hosts.length],
  path: `/api/v1/resource/${i}`,
  found_at: `2026-12-06T01:${String(i % 60).padStart(2, "0")}:${String((i * 7) % 60).padStart(2, "0")}.${String((i * 123) % 1000).padStart(3, "0")}Z`,
}));

const makeOpt = (value, textContent) => ({ value, textContent, dataset: {}, remove() {} });
const options = [
  makeOpt("", "All categories"),
  ...categories.map((c) => makeOpt(c, c)),
];
const select = {
  value: "",
  options,
  appendChild(opt) { this.options.push(opt); },
};

const state = {
  runtime: {
    scope_patterns: ["*.example.com", ...Array.from({ length: 30 }, (_, i) => `svc-${i}-*.example.com`)],
    excluded_scope_patterns: ["telemetry.example.com", ...Array.from({ length: 20 }, (_, i) => `noise-${i}-*.example.com`)],
  },
  filterSettings: {
    advancedSearchTerm: "api/v[0-9]+/item-[0-9]+",
    advancedSearchRegex: true,
    advancedSearchCaseSensitive: false,
    advancedSearchNegative: false,
    advancedSearchHeaders: false,
  },
};

const c = loadFunctions(
  [
    "getFilteredFindings", "updateCategoryFilter", "ensureFindingsCategoryOption",
    "isInScopeHost", "hostMatchesScopePattern",
    "normalizeHostForMatching", "asciiHost", "hostWithoutPort",
    "summaryMatchesAdvancedSearch", "summaryQuickSearchHaystack", "foldHeaderSearchText",
  ],
  {
    URL,
    state,
    findingsData,
    findingsSortKey: "found_at",
    findingsSortDir: "desc",
    SEVERITY_ORDER: { critical: 0, high: 1, medium: 2, low: 3, info: 4 },
    BUILTIN_FINDING_CATEGORIES: new Set(["header", "cookie", "disclosure", "cors", "csp", "jwt", "known_cve"]),
    document: { createElement: () => makeOpt("", "") },
    els: {
      findingsFilterSeverity: { value: "" },
      findingsFilterCategory: select,
      findingsFilterSearch: { value: "" },
      findingsInScopeOnly: { classList: { contains: (k) => k === "active" } },
    },
  },
);

console.log("=== Sniper Frontend JS Performance Benchmarks ===");

// 1. getFilteredFindings x 10 on 5,000 findings with scope + found_at sort
{
  const t0 = performance.now();
  let count = 0;
  for (let i = 0; i < 10; i++) {
    count = c.getFilteredFindings().length;
  }
  const ms = performance.now() - t0;
  console.log(`BENCH js_getFilteredFindings_10x_5k_rows: ${ms.toFixed(2)} ms (count=${count})`);
}

// 2. updateCategoryFilter x 20 on 5,000 findings
{
  const t0 = performance.now();
  for (let i = 0; i < 20; i++) {
    c.updateCategoryFilter();
  }
  const ms = performance.now() - t0;
  console.log(`BENCH js_updateCategoryFilter_20x_5k_rows: ${ms.toFixed(2)} ms`);
}

// 3. summaryMatchesAdvancedSearch regex on 5,000 rows x 10
{
  const rows = Array.from({ length: 5000 }, (_, i) => ({
    method: "GET",
    host: "api.example.com",
    path: `/api/v1/item-${i}`,
    status: 200,
    content_type: "application/json",
    user_note: "",
  }));
  const advFilters = {
    searchTerm: "api/v[0-9]+/item-[0-9]+",
    searchRegex: true,
    searchCaseSensitive: false,
    searchNegative: false,
    searchHeaders: false,
  };
  const t0 = performance.now();
  let matched = 0;
  for (let iter = 0; iter < 10; iter++) {
    matched = 0;
    for (let i = 0; i < rows.length; i++) {
      if (c.summaryMatchesAdvancedSearch(rows[i], advFilters)) matched++;
    }
  }
  const ms = performance.now() - t0;
  console.log(`BENCH js_summaryMatchesAdvancedSearch_regex_10x_5k_rows: ${ms.toFixed(2)} ms (matched=${matched})`);
}
