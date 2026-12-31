// Offline Target rendering and focus contracts with inert example.com data.
// The supplied DOM models node replacement/focus; this is not browser or native
// GUI proof, and no app bootstrap, scope action, API, or clipboard is exercised.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function classes(initial = []) {
  const values = new Set(initial);
  return {
    contains: value => values.has(value),
    add: value => values.add(value),
    remove: value => values.delete(value),
    toggle: (value, on) => (on ? values.add(value) : values.delete(value)),
  };
}

function decodeAttribute(text) {
  const entities = { amp: "&", lt: "<", gt: ">", quot: '"', "#039": "'" };
  return text.replace(/&(amp|lt|gt|quot|#039);/g, (_, name) => entities[name]);
}

function targetFixture(hosts = ["one.example.com", "two.example.com"]) {
  const document = { activeElement: null };
  let sessionId = "session-one", replaceHook = null, writes = 0, listeners = 0;
  const focusCalls = [], searches = [];
  function node(options = {}) {
    const handlers = new Map();
    const value = {
      dataset: {}, classList: classes(), isConnected: true, disabled: false,
      tabIndex: 0, visibility: "visible", rects: [1], parentElement: null,
      value: "", textContent: "",
      getClientRects() { return this.isConnected ? this.rects : []; },
      contains(child) {
        for (let current = child; current; current = current.parentElement) {
          if (current === this) return true;
        }
        return false;
      },
      closest(selector) {
        assert.equal(selector, ".target-host-toggle, .target-path-item");
        for (let current = this; current; current = current.parentElement) {
          if (current.classList.contains("target-host-toggle") || current.classList.contains("target-path-item")) return current;
        }
        return null;
      },
      focus(options) { focusCalls.push({ node: this, options }); document.activeElement = this; },
      addEventListener(type, callback) {
        listeners += 1;
        const callbacks = handlers.get(type) || [];
        callbacks.push(callback);
        handlers.set(type, callbacks);
      },
      click() { handlers.get("click")?.forEach(callback => callback({ target: this })); },
      ...options,
    };
    return value;
  }
  document.body = node();
  document.documentElement = node();
  document.activeElement = document.body;
  let modal = null;
  document.querySelector = selector => {
    assert.equal(selector, ".modal-backdrop:not(.hidden), dialog[open]");
    return modal;
  };
  const els = {
    targetShell: node(), targetScopeEditor: node(), targetScopeExcludeEditor: node(),
    targetScopeBlock: node(), saveTargetScopeButton: node(),
  };
  const tree = node({ parentElement: els.targetShell, buttons: [], paths: [] });
  tree.querySelectorAll = selector => {
    if (selector === "button.target-path-item") return tree.paths;
    if (selector === ".target-host-toggle, button.target-path-item") return [...tree.buttons, ...tree.paths];
    assert.equal(selector, ".target-host-toggle");
    return tree.buttons;
  };
  let html = "";
  Object.defineProperty(tree, "innerHTML", {
    get: () => html,
    set(value) {
      html = value;
      writes += 1;
      if (tree.contains(document.activeElement)) document.activeElement = document.body;
      tree.buttons.forEach(button => {
        button.isConnected = false;
        button.parentElement = null;
        button.label.isConnected = false;
      });
      // Read host identity and expansion from the real renderer's markup.
      tree.buttons = [...value.matchAll(/<button\s+(class="target-host-toggle[^]*?)<\/button>\s*<div class="target-path-list"([^>]*)>/g)]
        .map(([, content, pathAttrs]) => {
          const host = content.match(/data-target-host="([^"]*)"/);
          assert.ok(host, "Rendered host button must carry its exact identity");
          const expanded = content.match(/aria-expanded="([^"]*)"/)[1];
          const button = node({
            dataset: { targetHost: decodeAttribute(host[1]) },
            classList: classes(["target-host-toggle", ...(expanded === "true" ? ["expanded"] : [])]),
            parentElement: tree, expanded, pathsHidden: /\bhidden\b/.test(pathAttrs),
          });
          button.label = node({ parentElement: button });
          return button;
        });
      tree.paths = [...value.matchAll(/<button class="target-path-item"[^>]*data-history-search="([^"]*)"/g)]
        .map(([, search]) => node({ dataset: { historySearch: decodeAttribute(search) }, classList: classes(["target-path-item"]), parentElement: tree }));
      replaceHook?.();
    },
  });
  els.targetTree = tree;
  const state = {
    activeTool: "target", runtime: { scope_patterns: [], excluded_scope_patterns: [] },
    targetScopeDirty: false, targetScopeDraft: "", targetScopeExcludeDraft: "",
    targetScopeEditorSessionId: null, targetSiteMap: [], targetExpandedHosts: new Set(),
  };
  const context = loadFunctions([
    "renderTarget", "renderTargetScopeBlock", "syncTargetScopeDraft", "formatScopePatternsText", "escapeHtml",
  ], {
    document, els, state,
    window: { getComputedStyle: value => ({ visibility: value.visibility }) },
    currentSessionId: () => sessionId,
    formatStatus: value => String(value), formatTimestamp: value => `at ${value}`, formatRowTime: value => String(value), statusTone: () => "ok",
    searchHistoryFor: text => searches.push(text),
    fetch() { assert.fail("Passive Target tests must not make requests"); },
    copyTextToClipboard() { assert.fail("Passive Target tests must not use clipboard"); },
  });
  const fixture = {
    context, document, els, tree, state, focusCalls, searches, node,
    button(host) { return tree.buttons.find(button => button.dataset.targetHost === host); },
    setHosts(names) {
      state.targetSiteMap = names.map(host => ({
        host, paths: [{ path: "/display-only", methods: ["GET"], status: 200, last_seen: "inert" }],
        schemes: ["https"], request_count: 1, in_scope: false,
      }));
    },
    setSession(value) { sessionId = value; },
    setModal(value) { modal = value; },
    onReplace(callback) { replaceHook = callback; },
    focus(value) { document.activeElement = value; focusCalls.length = 0; },
    render() { context.renderTarget(); },
    // A read that brings one more captured request, so the tree is drawn again.
    redraw() {
      const before = writes;
      state.targetSiteMap[0].request_count += 1;
      context.renderTarget();
      assert.equal(writes, before + 1);
    },
    // What the renders did to the tree: writes of its markup, listeners added.
    counts: () => ({ writes, listeners }),
  };
  fixture.setHosts(hosts);
  fixture.render();
  return fixture;
}

function assertRestored(f, old, host) {
  const replacement = f.button(host);
  assert.notEqual(replacement, old);
  assert.equal(old.isConnected, false);
  assert.equal(f.document.activeElement, replacement);
  assert.equal(f.focusCalls.length, 1);
  assert.equal(f.focusCalls[0].node, replacement);
  assert.equal(f.focusCalls[0].options.preventScroll, true);
}

test("actual Target host click keeps focus on its replacement while expanding and collapsing", () => {
  const f = targetFixture();
  for (const expanded of [true, false, true, false]) {
    const old = f.button("two.example.com");
    f.focus(old);
    old.click();
    assertRestored(f, old, "two.example.com");
    assert.equal(f.state.targetExpandedHosts.has("two.example.com"), expanded);
    assert.equal(f.button("two.example.com").expanded, String(expanded));
    assert.equal(f.button("two.example.com").pathsHidden, !expanded);
    assert.equal(f.button("one.example.com").expanded, "false");
  }
});

// The Scope screen reads its site map every 1.2 seconds, and most reads bring
// what is already drawn.
test("a refresh that brings the same site map does not touch the tree", () => {
  const f = targetFixture();
  f.button("two.example.com").click();
  const one = f.button("one.example.com"), two = f.button("two.example.com"), before = f.counts();
  f.focus(two);
  f.setHosts(["one.example.com", "two.example.com"]);
  f.render();
  assert.deepEqual(f.counts(), before);
  assert.equal(f.button("one.example.com"), one);
  assert.equal(f.button("two.example.com"), two);
  assert.equal(two.isConnected, true);
  assert.equal(f.document.activeElement, two);
  assert.equal(f.focusCalls.length, 0);
});

test("a refresh that brings a changed site map draws the tree again", () => {
  const f = targetFixture();
  const old = f.button("two.example.com"), before = f.counts();
  f.state.targetSiteMap[1].request_count = 2;
  f.render();
  assert.deepEqual(f.counts(), { writes: before.writes + 1, listeners: before.listeners + 2 });
  assert.notEqual(f.button("two.example.com"), old);
  assert.equal(old.isConnected, false);
  assert.match(f.tree.innerHTML, /2 requests/);
  f.button("two.example.com").click();
  assert.equal(f.state.targetExpandedHosts.has("two.example.com"), true);
});

test("a tree drawn for one session is drawn again for another that would draw the same", () => {
  const f = targetFixture();
  for (const session of ["session-two", "session-one"]) {
    const old = f.button("two.example.com");
    f.setSession(session);
    f.render();
    assert.notEqual(f.button("two.example.com"), old);
    assert.equal(old.isConnected, false);
    assert.equal(f.tree.dataset.renderedSessionId, session);
  }
});

// On a large session the paths of folded hosts were most of the tree.
test("only an unfolded host has its paths in the tree", () => {
  const f = targetFixture();
  const cards = () => f.tree.innerHTML.split('<section class="target-host-card').slice(1);
  assert.doesNotMatch(f.tree.innerHTML, /target-path-item/);
  f.button("two.example.com").click();
  assert.doesNotMatch(cards()[0], /target-path-item/);
  assert.match(cards()[1], /<button class="target-path-item"[^>]*>[^]*?<span class="target-path-title" title="\/display-only">\/display-only</);
  f.button("two.example.com").click();
  assert.doesNotMatch(f.tree.innerHTML, /target-path-item/);
  assert.match(cards()[1], /1 request · 1 path</, "TLS is the rule and has no word");
});

test("a captured path opens HTTP on its requests and keeps focus; a path that was only found does not", () => {
  const f = targetFixture(["one.example.com"]);
  const [host] = f.state.targetSiteMap;
  host.schemes = ["https", "http"];
  host.paths[0].note_count = 2;
  host.paths.push({ path: "/found", methods: ["GET"], captured: false, discovered: true, recon_sources: ["sitemap"], last_seen: "found" });
  f.button("one.example.com").click();
  assert.match(f.tree.innerHTML, /1 request · 2 paths · http</);
  assert.match(f.tree.innerHTML, /title="Last captured at inert">inert</);
  assert.match(f.tree.innerHTML, /<span class="target-path-meta">2 notes</);
  assert.match(f.tree.innerHTML, /<div class="target-path-item">[^]*?\/found<[^]*?title="Recon: sitemap">Not captured</);
  assert.equal(f.tree.paths.length, 1);
  const [path] = f.tree.paths;
  f.focus(path);
  path.click();
  assert.deepEqual(f.searches, ["one.example.com /display-only"]);
  f.redraw();
  assert.notEqual(f.tree.paths[0], path);
  assert.equal(f.document.activeElement, f.tree.paths[0]);
});

test("the search of a path goes to HTTP as if it had been typed there", () => {
  const calls = [];
  const searchInput = { value: "", dispatchEvent: event => calls.push([event.type, searchInput.value]) };
  const context = loadFunctions(["searchHistoryFor"], {
    els: { searchInput }, Event: class { constructor(type) { this.type = type; } },
    setActiveTool: tool => calls.push(tool), setActiveProxyTab: tab => calls.push(tab), renderToolPanels() {},
  });
  context.searchHistoryFor("one.example.com /a");
  assert.deepEqual(calls, ["proxy", "http-history", ["search", "one.example.com /a"]]);
});

test("unfolding a host draws the paths that the last read brought", () => {
  const f = targetFixture();
  const before = f.counts();
  f.setHosts(["one.example.com", "two.example.com"]);
  f.state.targetSiteMap[1].paths[0].status = 404;
  f.render();
  assert.deepEqual(f.counts(), before);
  f.button("two.example.com").click();
  assert.match(f.tree.innerHTML, /target-path-status[^>]*>404<[^]*?title="Last captured at inert"/);
});

test("periodic refresh that draws the tree again preserves host focus even after forced scope-draft sync", () => {
  const f = targetFixture();
  const old = f.button("two.example.com");
  f.state.targetExpandedHosts.add("two.example.com");
  f.focus(old);
  f.context.syncTargetScopeDraft(true);
  assert.equal(f.state.targetScopeEditorSessionId, null);
  f.redraw();
  assertRestored(f, old, "two.example.com");
  assert.equal(f.button("two.example.com").expanded, "true");
});

test("focus inside a host button returns to that button after replacement", () => {
  const f = targetFixture();
  const old = f.button("two.example.com");
  f.focus(old.label);
  f.redraw();
  assertRestored(f, old, "two.example.com");
});

test("reordered hosts retain exact focused identity rather than a list index", () => {
  const f = targetFixture();
  const old = f.button("two.example.com");
  f.focus(old);
  f.setHosts(["two.example.com", "three.example.com", "one.example.com"]);
  f.render();
  assertRestored(f, old, "two.example.com");
});

test("Unicode and quoted host identity survives escaped markup without selector interpolation", () => {
  const host = 'café-文-😀-"quote"-\'single\'-[x]&.example.com';
  const f = targetFixture(["one.example.com", host, "CAFE.example.com"]);
  const old = f.button(host);
  assert.ok(old);
  f.focus(old);
  old.click();
  assertRestored(f, old, host);
  assert.equal(f.state.targetExpandedHosts.has(host), true);
});

test("host matching does not fold case or Unicode normalization when the exact host disappears", () => {
  const host = "Café.example.com";
  const f = targetFixture([host, "café.example.com", "Cafe\u0301.example.com"]);
  f.focus(f.button(host));
  f.setHosts(["café.example.com", "Cafe\u0301.example.com"]);
  f.render();
  assert.equal(f.document.activeElement, f.document.body);
  assert.equal(f.focusCalls.length, 0);
});

for (const remaining of [["one.example.com"], []]) {
  test(`removed focused host has no fallback with ${remaining.length} remaining hosts`, () => {
    const f = targetFixture();
    f.state.targetExpandedHosts.add("two.example.com");
    f.focus(f.button("two.example.com"));
    f.setHosts(remaining);
    f.render();
    assert.equal(f.document.activeElement, f.document.body);
    assert.equal(f.focusCalls.length, 0);
    assert.equal(f.state.targetExpandedHosts.has("two.example.com"), false);
    if (!remaining.length) assert.match(f.tree.innerHTML, /No hosts yet/);
  });
}

test("initial render and unchanged empty state do not invent focus", () => {
  const f = targetFixture([]);
  f.render();
  assert.equal(f.document.activeElement, f.document.body);
  assert.equal(f.focusCalls.length, 0);
});

for (const name of ["targetScopeEditor", "targetScopeExcludeEditor", "saveTargetScopeButton"]) {
  test(`Target refresh leaves ${name} focus and unsaved scope text alone`, () => {
    const f = targetFixture();
    f.state.targetScopeDirty = true;
    f.state.targetScopeDraft = "*.draft.example.com";
    f.state.targetScopeExcludeDraft = "excluded.example.com";
    f.els.targetScopeEditor.value = f.state.targetScopeDraft;
    f.els.targetScopeExcludeEditor.value = f.state.targetScopeExcludeDraft;
    f.focus(f.els[name]);
    f.redraw();
    assert.equal(f.document.activeElement, f.els[name]);
    assert.equal(f.focusCalls.length, 0);
    assert.equal(f.els.targetScopeEditor.value, "*.draft.example.com");
    assert.equal(f.els.targetScopeExcludeEditor.value, "excluded.example.com");
    assert.equal(f.state.targetScopeDirty, true);
  });
}

test("a similarly classed button outside the current Target tree never transfers focus", () => {
  const f = targetFixture();
  const outside = f.node({ classList: classes(["target-host-toggle"]), dataset: { targetHost: "two.example.com" } });
  f.focus(outside);
  f.redraw();
  assert.equal(f.document.activeElement, outside);
  assert.equal(f.focusCalls.length, 0);
});

for (const moment of ["before", "during"]) {
  for (const kind of ["other control", "modal"]) {
    test(`${kind} focused ${moment} Target replacement is never displaced`, () => {
      const f = targetFixture();
      const other = f.node();
      const change = () => {
        if (kind === "modal") f.setModal(f.node());
        f.document.activeElement = other;
      };
      f.focus(f.button("two.example.com"));
      if (moment === "before") change(); else f.onReplace(change);
      f.redraw();
      assert.equal(f.document.activeElement, other);
      assert.equal(f.focusCalls.length, 0);
    });
  }
}

test("a newer unrelated detached focus owner is not treated as lost host focus", () => {
  const f = targetFixture();
  const other = f.node({ isConnected: false });
  f.focus(f.button("two.example.com"));
  f.onReplace(() => { f.document.activeElement = other; });
  f.redraw();
  assert.equal(f.document.activeElement, other);
  assert.equal(f.focusCalls.length, 0);
});

for (const remainingFocus of ["null", "original detached element"]) {
  test(`replacement restores the host when focus is ${remainingFocus}`, () => {
    const f = targetFixture();
    const old = f.button("two.example.com");
    f.focus(old);
    f.onReplace(() => { f.document.activeElement = remainingFocus === "null" ? null : old; });
    f.redraw();
    assertRestored(f, old, "two.example.com");
  });
}

for (const [name, change] of [
  ["disabled", button => { button.disabled = true; }],
  ["unfocusable", button => { button.tabIndex = -1; }],
  ["detached", button => { button.isConnected = false; }],
  ["without layout", button => { button.rects = []; }],
  ["hidden", button => { button.visibility = "hidden"; }],
]) {
  test(`a ${name} replacement host button does not receive focus`, () => {
    const f = targetFixture();
    f.focus(f.button("two.example.com"));
    f.onReplace(() => change(f.button("two.example.com")));
    f.redraw();
    assert.equal(f.document.activeElement, f.document.body);
    assert.equal(f.focusCalls.length, 0);
  });
}

for (const moment of ["before", "during"]) {
  for (const [name, change] of [
    ["inactive Target", f => { f.state.activeTool = "proxy"; }],
    ["hidden Target panel", f => { f.els.targetShell.classList.add("hidden"); }],
    ["hidden tree layout", f => { f.tree.rects = []; }],
    ["hidden tree visibility", f => { f.tree.visibility = "hidden"; }],
    ["detached tree", f => { f.tree.isConnected = false; }],
    ["visible modal", f => { f.setModal(f.node()); }],
  ]) {
    test(`${name} ${moment} render suppresses focus restoration`, () => {
      const f = targetFixture();
      f.focus(f.button("two.example.com"));
      if (moment === "before") change(f); else f.onReplace(() => change(f));
      f.redraw();
      assert.equal(f.document.activeElement, f.document.body);
      assert.equal(f.focusCalls.length, 0);
    });
  }
}

test("replacing the Target tree reference during rendering prevents stale-tree restoration", () => {
  const f = targetFixture();
  f.focus(f.button("two.example.com"));
  f.onReplace(() => { f.els.targetTree = f.node({ querySelectorAll: () => [] }); });
  f.redraw();
  assert.equal(f.document.activeElement, f.document.body);
  assert.equal(f.focusCalls.length, 0);
});

for (const moment of ["before", "during"]) {
  test(`session change ${moment} render does not transfer focus to the same host in a different session`, () => {
    const f = targetFixture();
    f.focus(f.button("two.example.com"));
    const change = () => { f.setSession("session-two"); f.context.syncTargetScopeDraft(true); };
    if (moment === "before") change(); else f.onReplace(change);
    f.redraw();
    assert.equal(f.document.activeElement, f.document.body);
    assert.equal(f.focusCalls.length, 0);
  });
}

test("after a session change the freshly rendered tree can preserve its own focus", () => {
  const f = targetFixture();
  f.setSession("session-two");
  f.context.syncTargetScopeDraft(true);
  f.render();
  const old = f.button("two.example.com");
  f.focus(old);
  old.click();
  assertRestored(f, old, "two.example.com");
});

test("a tree without a current session never restores a previous host's focus", () => {
  const f = targetFixture();
  f.setSession(null);
  f.render();
  f.focus(f.button("two.example.com"));
  f.context.syncTargetScopeDraft(true);
  f.render();
  assert.equal(f.document.activeElement, f.document.body);
  assert.equal(f.focusCalls.length, 0);
});


test("Recon discoveries show provenance without implying captured traffic or a live status", () => {
  const f = targetFixture(["example.com"]);
  f.state.targetSiteMap[0].request_count = 0;
  f.state.targetSiteMap[0].paths = [{
    path: "/archived?item=1", methods: ["GET"], status: null,
    captured: false, discovered: true, last_seen: "discovery-time",
    recon_sources: ["wayback", "<script>"], recon_kinds: ["history", "candidate"],
  }];
  f.button("example.com").click();
  assert.match(f.tree.innerHTML, /0 requests/);
  assert.match(f.tree.innerHTML, /title="Recon: wayback, &lt;script&gt; · history, candidate">Not captured</);
  assert.match(f.tree.innerHTML, /title="Last discovered at discovery-time"/);
  assert.doesNotMatch(f.tree.innerHTML, /null|<script>|Last captured/);
});

test("captured paths with Recon evidence retain captured status and source labels", () => {
  const f = targetFixture(["example.com"]);
  Object.assign(f.state.targetSiteMap[0].paths[0], {
    captured: true, discovered: true, recon_sources: ["crawler"], recon_kinds: ["live"],
  });
  f.button("example.com").click();
  assert.match(f.tree.innerHTML, /title="Recon: crawler · live"/);
  assert.match(f.tree.innerHTML, /target-path-status[^>]*>200<[^]*?title="Last captured at inert"/);
  assert.doesNotMatch(f.tree.innerHTML, /not captured/i);
});

test("legacy sitemap responses remain captured, and an empty site map says so", () => {
  const f = targetFixture(["example.com"]);
  f.button("example.com").click();
  assert.match(f.tree.innerHTML, /<button class="target-path-item"[^]*?target-path-status[^>]*>200</);
  // A session that is loading has none that is known.
  f.state.targetSiteMap = null;
  f.render();
  assert.equal(f.tree.innerHTML, "");
  f.setHosts([]);
  f.render();
  assert.match(f.tree.innerHTML, /No hosts yet/);
});

// Save is there while there is something to save; the map refreshes itself.
test("Save shows only while the scope has unsaved edits", () => {
  const f = targetFixture();
  f.render();
  assert.equal(f.els.saveTargetScopeButton.classList.contains("hidden"), true);
  f.state.targetScopeDirty = true;
  f.render();
  assert.equal(f.els.saveTargetScopeButton.classList.contains("hidden"), false);
});

// Save appearing grew the header by about 9px and pushed the host lists down;
// saving pulled them back up. Hidden, it keeps its place, and both Scope
// headers keep the height they have with it.
test("hiding Scope's Save moves nothing on the Scope screen", () => {
  const css = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/styles.css"), "utf8");
  assert.match(css, /#saveTargetScopeButton\.hidden \{[^}]*display: inline-block !important;[^}]*visibility: hidden;/);
  assert.match(css, /\.target-shell \.panel-toolbar \{[^}]*min-height: calc\(var\(--control-h\) \+ 24px\);/);
});

// Explicit user policy: show both scope classifications without changing matching.
test("a host shows its current scope classification in both directions", () => {
  const f = targetFixture(["in.example.com", "out.example.com"]);
  f.state.targetSiteMap[0].in_scope = true;
  f.render();
  const [inside, outside] = f.tree.innerHTML.split('<section class="target-host-card').slice(1);
  assert.match(inside, /detail-chip ok">In scope/);
  assert.doesNotMatch(inside, /Out of scope/);
  assert.match(outside, /^ out-of-scope">/, "its row is dim");
  assert.match(outside, /<span class="target-path-meta">Out of scope</);
  f.state.targetSiteMap[0].in_scope = false;
  f.state.targetSiteMap[1].in_scope = true;
  f.render();
  const [changedInside, changedOutside] = f.tree.innerHTML.split('<section class="target-host-card').slice(1);
  assert.match(changedInside, /Out of scope/);
  assert.match(changedOutside, /detail-chip ok">In scope/);
  f.state.targetSiteMap[0].in_scope = true;
  f.state.targetSiteMap[1].in_scope = false;
  f.render();
  assert.match(f.tree.innerHTML.split('<section class="target-host-card')[1], /detail-chip ok">In scope/);
});

test("the Scope screen names its two halves and has no Reload", () => {
  const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
  assert.match(html, /<h2 id="targetRulesTitle">Scope<\/h2>/);
  assert.match(html, /<h2 id="targetPathsTitle">Site map<\/h2>/);
  assert.match(html, /id="saveTargetScopeButton"[^>]*>Save<\/button>/);
  assert.doesNotMatch(html, /id="reloadTargetButton"/);
});
