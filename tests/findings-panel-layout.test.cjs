// Source/state contracts and a bounded flex allocation model, not browser or
// WKWebView geometry. All data is synthetic; no app startup or requests run.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const [css, html, app] = ["styles.css", "index.html", "app.js"].map((name) => fs.readFileSync(path.join(__dirname, "../web", name), "utf8"));

function element() {
  const classes = new Set();
  return {
    style: {}, textContent: "", dataset: {},
    classList: {
      contains: name => classes.has(name),
      add: name => classes.add(name), remove: name => classes.delete(name),
      toggle(name, enabled) { if (enabled) classes.add(name); else classes.delete(name); },
    },
  };
}

function tabFixture() {
  const els = Object.fromEntries([
    "proxyShell", "colorTagFilter", "filterBar", "trafficRegion", "historyWorkbenchResizer",
    "lowerWorkbench", "interceptPanel", "websocketPanel", "matchReplacePanel", "findingsPanel",
    "oastPanel", "proxySettingsPanel",
  ].map(key => [key, element()]));
  let loads = 0;
  const state = { activeProxyTab: "findings" };
  const context = loadFunctions(["renderProxyPanels"], {
    document: { getElementById(id) { assert.equal(id, "tcpPanel"); return null; } },
    els, state, proxyTabs: [], sanitizeActiveProxyTab: value => value,
    loadFindings() { loads++; }, applySavedWebsocketPaneWidth() {}, renderMatchReplaceRules() {},
  });
  return { els, state, render: () => context.renderProxyPanels(), get loads() { return loads; } };
}

test("first Findings entry gets its own track without touching the saved HTTP split", () => {
  const f = tabFixture();
  f.els.proxyShell.style["--workbench-pane-height"] = "420px";
  f.render();
  assert.equal(f.els.proxyShell.classList.contains("findings-active"), true);
  assert.equal(f.els.findingsPanel.classList.contains("hidden"), false);
  assert.equal(f.els.lowerWorkbench.classList.contains("hidden"), true);
  assert.equal(f.els.proxyShell.style["--workbench-pane-height"], "420px");
  assert.equal(f.loads, 1);
});

test("leaving and repeatedly reentering Findings restores the appropriate shell layout", () => {
  const f = tabFixture();
  for (const tab of ["http-history", "intercept", "websockets-history", "replace", "oast", "proxy-settings"]) {
    for (let repeat = 0; repeat < 3; repeat++) {
      f.state.activeProxyTab = "findings"; f.render();
      assert.equal(f.els.proxyShell.classList.contains("findings-active"), true);
      f.state.activeProxyTab = tab; f.render();
      assert.equal(f.els.proxyShell.classList.contains("findings-active"), false);
      assert.equal(f.els.findingsPanel.classList.contains("hidden"), true);
    }
  }
});

test("Findings owns a definite full-height track independently of HTTP media-query tracks", () => {
  const ownTrack = css.match(/\.proxy-shell\.findings-active\s*\{([^}]+)\}/);
  assert.ok(ownTrack);
  assert.match(ownTrack[1], /grid-template-rows:\s*auto minmax\(0,\s*1fr\)/);
  assert.doesNotMatch(ownTrack[1], /workbench-pane-height/);
  const panel = css.match(/#findingsPanel\s*\{([^}]+)\}/);
  assert.match(panel[1], /height:\s*100%/);
  assert.match(panel[1], /flex-direction:\s*column/);
  // Both .proxy-shell.findings-active and #findingsPanel outrank the generic
  // .proxy-shell declarations in the height/width media queries.
  assert.equal((css.match(/\.proxy-shell\.findings-active\s*\{/g) || []).length, 1);
});

function dragFixture() {
  const listeners = new Map();
  const document = { body: element(),
    addEventListener(type, fn) { listeners.set(type, fn); },
    removeEventListener(type) { listeners.delete(type); },
  };
  const window = { addEventListener() {}, removeEventListener() {} };
  const resizer = element();
  resizer.addEventListener = (type, fn) => { resizer[type] = fn; };
  let available = 600;
  const table = element(), detail = element();
  table.style.flex = "1 1 0px";
  detail.style.flex = "0 0 240px";
  // This model covers only these two flex items after toolbar/handle space has
  // been removed. It is intentionally not a CSS engine or rendering assertion.
  const geometry = () => {
    const [grow, shrink, basis] = detail.style.flex.split(/\s+/).map(parseFloat);
    const h = shrink ? Math.max(120, Math.min(basis, available - 60)) : basis;
    const t = Number.parseFloat(table.style.flex) > 0 ? Math.max(60, available - h)
      : Number.parseFloat(table.style.flex.split(/\s+/)[2]);
    return { table: t, detail: h, unused: available - t - h };
  };
  table.getBoundingClientRect = () => ({ height: geometry().table });
  detail.getBoundingClientRect = () => ({ height: geometry().detail });
  const context = loadFunctions(["initFindingsResizer"], { document, window,
    els: { findingsDetailResizer: resizer, findingsDetailPanel: detail,
      findingsPanel: { querySelector: () => table } },
  });
  context.initFindingsResizer();
  return {
    table, detail, geometry,
    resize(value) { available = value; },
    drag(delta) {
      resizer.mousedown({ clientY: 300, preventDefault() {} });
      listeners.get("mousemove")({ clientY: 300 + delta, buttons: 1 });
      listeners.get("mouseup")();
    },
  };
}

test("a chosen detail height leaves the table flexible through viewport growth and shrinkage", () => {
  const f = dragFixture();
  f.drag(-50);
  assert.equal(f.table.style.flex, "1 1 0px");
  assert.equal(f.detail.style.flex, "0 1 290px");
  for (const [height, table, detail] of [[1000, 710, 290], [250, 60, 190], [1000, 710, 290]]) {
    f.resize(height);
    assert.deepEqual(f.geometry(), { table, detail, unused: 0 });
  }
  f.drag(-50);
  assert.deepEqual(f.geometry(), { table: 660, detail: 340, unused: 0 });
});

test("split limits and chosen detail height survive repeated drags", () => {
  const f = dragFixture();
  f.drag(10000);
  assert.deepEqual(f.geometry(), { table: 480, detail: 120, unused: 0 });
  f.drag(-10000);
  assert.deepEqual(f.geometry(), { table: 60, detail: 540, unused: 0 });
  const chosen = f.detail.style.flex;
  f.resize(300);
  assert.deepEqual(f.geometry(), { table: 60, detail: 240, unused: 0 });
  f.resize(600);
  assert.equal(f.detail.style.flex, chosen);
  assert.deepEqual(f.geometry(), { table: 60, detail: 540, unused: 0 });
});

test("a long URL in a toolbar kicker cannot push the card's buttons out of view", () => {
  // A held item's title is its URL, beside Drop and Forward, and Compare's
  // title is two. A path with nothing to break at used to widen the card's
  // grid track past the card.
  assert.match(css, /\.panel-card \{[^}]*grid-template-columns: minmax\(0, 1fr\);/);
  assert.match(css, /#interceptDetailTitle,\s*#compareTitle \{[^}]*overflow-wrap: anywhere;/);
  // Squeezed by a long URL, Drop and Forward used to stack.
  assert.match(css, /#interceptRequestActions,\s*#responseInterceptActions \{[^}]*flex: none;/);
});

test("what the other columns leave is the Title's, which tells one finding from another", () => {
  const wide = css.slice(css.indexOf("/* Findings column widths */"), css.indexOf("/* The title says what the category does"));
  assert.match(wide, /\.findings-table \.findings-col-title \{ width: auto; \}/);
  // It has no width of its own to drag.
  assert.match(wide, /\.findings-table \.findings-col-title \.findings-col-resize \{ display: none; \}/);
  const app = fs.readFileSync(path.join(__dirname, "../web/app.js"), "utf8");
  const rules = app.match(/const FINDINGS_COL_RULES = \{([^]*?)\n\};/)[1];
  const widths = Object.fromEntries([...rules.matchAll(/(\w+):\s+\{ default: (\d+)/g)].map(([, key, width]) => [key, Number(width)]));
  // 860 px is what two open side panels leave of a window of 1440. The category
  // gives its room to the title there.
  const narrow = css.match(/@container workspace \(max-width: 1000px\) \{\s*\.findings-table \{ width: 100%; \}([^]*?)\n\}/)[1];
  assert.match(narrow, /\.findings-table \.findings-col-category \{ display: none; \}/);
  const { severity, host, path: address, time } = widths, least = Number(narrow.match(/\.findings-col-path \{ width: min\(var\(--fc-path\), (\d+)px\); \}/)[1]);
  assert.ok(860 - severity - host - least - time >= 300, "the title has room for some 50 letters there");
  // An address does not pay for it where there is room for both.
  assert.ok(address >= 200, "the path has room for a query");
  const others = Object.values(widths).reduce((sum, width) => sum + width) - widths.title;
  assert.ok(1000 - others >= 270, "nor does the title for the category");
});

test("the row that was pressed looks selected while the pointer is on it still", () => {
  assert.match(css, /\.findings-table \.history-row:not\(\.selected\):hover td \{/);
  assert.match(css, /\.recon-table tbody tr:not\(\.recon-selected\):hover td \{/);
  assert.match(css, /\.session-table \.history-row:not\(\.selected\):hover td \{/);
});

// Nothing else says why Retest is gone, and a name can fill the line by itself.
test("that the sequence was deleted is not cut off behind a long name", () => {
  assert.match(css, /\.findings-check \.view-tab:disabled \{[^}]*white-space: normal;/);
});

// It is a flex box, which the attribute alone does not hide: "Try as another site…"
// stood in the menu of each finding.
test("an entry of a menu that does not fit is not shown", () => {
  assert.match(css, /\.context-menu-item\[hidden\][^{]*\{ display: none; \}/);
});

test("the menu of an open finding has Copy report, as that of its row", () => {
  const menu = html.slice(html.indexOf('id="findingsDetailJump"'), html.indexOf('id="findingsDetailHide"'));
  assert.match(menu, /id="findingsDetailReport" type="button" role="menuitem">Copy report</);
  assert.match(app, /findingsDetailReport\?\.addEventListener\("click", \(\) => copyFindingsReport\(/);
});
