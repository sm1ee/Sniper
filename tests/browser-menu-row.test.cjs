// The browser menu's rows, as markup. No app startup, API, or DOM.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const { browserMenuRowHtml } = loadFunctions(["escapeHtml", "browserMenuRowHtml"]);

const missing = (overrides = {}) => ({
  browser: "edge",
  installed: false,
  install_url: "https://www.microsoft.com/edge/download",
  ...overrides,
});

test("a browser that is not installed links to its vendor's download page", () => {
  const html = browserMenuRowHtml(missing());
  assert.match(html, /<a class="browser-menu-install" href="https:\/\/www\.microsoft\.com\/edge\/download"/);
  assert.match(html, /target="_blank" rel="noopener noreferrer"/, "opens outside the app, without a handle back");
  assert.match(html, /aria-label="Install Edge"/);
  assert.match(html, /data-open="edge"[^>]*disabled/, "the row itself still cannot be opened");
  assert.doesNotMatch(html, /Not installed/, "the link replaces the label");
});

test("a browser is named as its maker writes it", () => {
  assert.match(browserMenuRowHtml(missing({ browser: "browseros-neo" })), /<span>BrowserOS neo<\/span>/);
  assert.match(browserMenuRowHtml(missing({ browser: "chrome" })), /<span>Chrome<\/span>/);
});

test("only an https address becomes a link", () => {
  for (const url of ["javascript:alert(1)", "http://example.com/", "data:text/html,x", "//example.com/", "", undefined]) {
    const html = browserMenuRowHtml(missing({ install_url: url }));
    assert.doesNotMatch(html, /<a /, `linked ${JSON.stringify(url)}`);
    assert.match(html, /Not installed/, "without a link the row says so");
  }
});

test("an address cannot break out of its attribute", () => {
  const html = browserMenuRowHtml(missing({ install_url: 'https://example.com/"><img src=x onerror=alert(1)>' }));
  assert.doesNotMatch(html, /<img/);
  assert.match(html, /&quot;&gt;&lt;img/);
});

test("an installed browser has no link, whatever the catalog says", () => {
  const html = browserMenuRowHtml({ browser: "chrome", installed: true, default: true, install_url: "https://example.com/" });
  assert.doesNotMatch(html, /<a /);
  assert.match(html, /Default/);
  assert.doesNotMatch(html, /disabled/);
});

test("a saved choice that was uninstalled keeps its Use auto button beside the link", () => {
  const html = browserMenuRowHtml(missing({ browser: "brave", install_url: "https://brave.com/download/", preferred: true }));
  assert.match(html, /data-prefer="auto"/);
  assert.match(html, /<a class="browser-menu-install"/);
  assert.match(html, /browser-menu-row has-pin has-install/);
});

test("names and hints are escaped", () => {
  const html = browserMenuRowHtml(missing({ browser: "<b>x</b>", install_hint: 'say "hi" <now>' }));
  assert.doesNotMatch(html, /<b>/);
  assert.match(html, /title="say &quot;hi&quot; &lt;now&gt;"/);
});

test("what an installed browser still lacks is said on hover, not in a paragraph under its row", () => {
  const hint = 'The agent command is installed separately; see "the docs".';
  const html = browserMenuRowHtml({ browser: "aside", installed: true, driver: "aside-cli",
    requirements: [{ name: "aside", found: false, hint }, { name: "skill", found: true, hint: "never shown" }, { name: "other", found: false }] });
  assert.match(html, /data-open="aside" title="The agent command is installed separately; see &quot;the docs&quot;\. other"/);
  assert.doesNotMatch(html, /browser-menu-hint|never shown/);
  // Nothing lacking, nothing said.
  assert.match(browserMenuRowHtml({ browser: "chrome", installed: true, driver: "cdp", requirements: [{ name: "x", found: true, hint: "y" }] }), /data-open="chrome" title=""/);
});

test("a browser built for an agent is marked, a plain CDP one is not", () => {
  assert.match(browserMenuRowHtml({ browser: "ego", installed: true, driver: "ego-cli" }), /browser-menu-agent/);
  // The mark is the word, in the menu's own quiet text, and not a sparkle.
  assert.match(browserMenuRowHtml({ browser: "ego", installed: true, driver: "ego-cli" }),
    /<span class="browser-menu-agent" title="Built for AI agents">AI<\/span>/);
  const css = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/styles.css"), "utf8").replace(/\r\n/g, "\n");
  assert.match(css, /^\.browser-menu-agent \{[^}]*color: var\(--text-dim\);[^}]*font-size: var\(--font-2xs\);/m);
  assert.doesNotMatch(browserMenuRowHtml({ browser: "chrome", installed: true, driver: "cdp" }), /browser-menu-agent/);
});
