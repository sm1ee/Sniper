// The finding description strip showed two lines of any detail, so a known-
// vulnerability finding's advisory list, and a template's references, could
// not be read in the UI.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function render(detail, also_at, more = {}) {
  const desc = { innerHTML: "" };
  const c = loadFunctions(
    ["renderFindingDescription", "findingNote", "severityLabel", "escapeHtml"],
    { els: { findingsDetailDesc: desc } },
  );
  c.renderFindingDescription({ detail, also_at, ...more });
  return desc.innerHTML;
}

test("a one-line detail stays a clamped line", () => {
  const html = render("Server banner names nginx 1.18.0.");
  assert.match(html, /<span class="findings-desc-text">Server banner names nginx 1\.18\.0\.<\/span>/);
  assert.doesNotMatch(html, /<details/);
});

test("a longer detail opens from its first line, line breaks kept and text escaped", () => {
  const html = render("Tentative: matched on the version string alone (jQuery 3.4.1).\n\nCVE-2020-11023 · medium · KEV\n<img src=x onerror=alert(1)>");
  assert.match(html, /<details class="findings-desc-more"><summary class="findings-desc-summary">Tentative: matched on the version string alone \(jQuery 3\.4\.1\)\.<\/summary>/);
  assert.match(html, /<div class="findings-desc-rest">\nCVE-2020-11023 · medium · KEV\n&lt;img src=x onerror=alert\(1\)&gt;<\/div><\/details>/);
  const css = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/styles.css"), "utf8").replace(/\r\n/g, "\n");
  assert.match(css, /\.findings-desc-rest \{[^}]*white-space: pre-line;/);
});

test("the other addresses of a finding open behind its line", () => {
  const html = render("The token has no exp claim.", ["api.example.com", "www.example.com"]);
  assert.match(html, /<summary class="findings-desc-summary">The token has no exp claim\. Also at 2 other addresses\.<\/summary>/);
  assert.match(html, /<div class="findings-desc-rest">api\.example\.com\nwww\.example\.com<\/div>/);
  assert.match(render("One.", ["api.example.com/v3/api-docs"]), /One\. Also at 1 other address\./);
  assert.doesNotMatch(render("One.", []), /Also at/);
});

test("a note and the first severity stand below the words of the rule, which stay", () => {
  const html = render("The rule says this.", [], { note: "Only <staff>.\nAsk Bob.", severity: "low", original: { severity: "high" } });
  assert.match(html, /^<span class="findings-desc-text">The rule says this\.<\/span><div class="findings-desc-note">/);
  assert.match(html, /Note: Only &lt;staff&gt;\.\nAsk Bob\.\nSeverity was High at first\.<\/div>$/);
  // An added one has its own words there, and no rule to keep.
  assert.doesNotMatch(render("Mine.", [], { original: { title: "Before", note: "Before" } }), /desc-note|Before/);
});
