// Stylesheet text only: how per-row labels read in History and Scope.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");

// Windows checkouts use CRLF; the rules below are matched line by line.
const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8").replace(/\r\n/g, "\n");
const rule = (selector) => css.match(new RegExp(`^${selector.replace(/[.*()[\]]/g, "\\$&")} \\{([^}]*)\\}`, "m"))?.[1] ?? "";

// A bordered pill on every row was louder than the data, as it was for
// Method and Status before them.
test("History's TLS reads as toned text like Method, not a pill", () => {
  assert.doesNotMatch(css, /^\.tls-badge,$/m, "TLS is no longer in the pill group");
  const tls = rule(".tls-badge");
  assert.match(tls, /font-weight: 600;/);
  assert.doesNotMatch(tls, /border|background|border-radius|padding/);
});

// In scope is gold in the Map inspector; the Scope site map now matches it.
test("Scope's site map marks in-scope hosts in the Map inspector's gold", () => {
  const gold = css.match(/((?:^[^{}\n]+,\n)*^[^{}\n]+) \{ color: var\(--point-text, var\(--point\)\); background: var\(--point-soft\); border-color: var\(--point-border\); \}/m)?.[1] ?? "";
  assert.match(gold, /\.service-map-detail \.detail-chip\.ok/);
  assert.match(gold, /\.target-host-actions \.detail-chip\.ok/);
});

test("shared app surfaces use flat theme fills without decorative gloss", () => {
  const body = css.match(/^html,\nbody \{([^}]*)\}/m)[1];
  const controls = css.match(/^\.utility-button \{([^}]*)\}/m)[1];
  assert.match(body, /background: var\(--bg\);/);
  assert.match(controls, /background: var\(--panel-elevated\);/);
  for (const block of [body, controls, rule(".modal-card"), rule(".primary-action")]) {
    assert.doesNotMatch(block, /(?:radial|linear)-gradient/);
  }
  assert.doesNotMatch(controls, /box-shadow:/);
  assert.match(rule(".modal-card"), /box-shadow: var\(--shadow\);/, "floating dialogs retain depth");
  assert.match(rule(".primary-action"), /background: var\(--point-soft\);/);
  assert.match(rule(".primary-action"), /border-color: var\(--point-border\);/);
});

test("functional progress, selection and keyboard focus cues remain", () => {
  assert.match(rule(".templates-progress:indeterminate"), /linear-gradient\(90deg, transparent, var\(--point\), transparent\)/);
  assert.match(rule(".templates-progress:indeterminate"), /animation: templates-progress-slide/);
  assert.match(rule(".service-map-card.selected"), /background: linear-gradient\(var\(--point-soft\), var\(--point-soft\)\), var\(--panel\)/);
  assert.match(rule(".tools-output-list .value:focus-within"), /outline: 2px solid var\(--point\)/);
  assert.match(css, /\.primary-action:disabled,[\s\S]*?opacity: 0\.35/);
});

function themeProperties(block) {
  return Object.fromEntries([...block.matchAll(/(--[\w-]+)\s*:\s*([^;]+);/g)].map(match => [match[1], match[2].trim()]));
}
function rgba(value) {
  if (value.startsWith("#")) {
    let hex = value.slice(1);
    if (hex.length === 3) hex = [...hex].map(char => char + char).join("");
    assert.equal(hex.length, 6);
    return [0, 2, 4].map(index => parseInt(hex.slice(index, index + 2), 16) / 255).concat(1);
  }
  const values = value.match(/[\d.]+/g).map(Number);
  return values.slice(0, 3).map(number => number / 255).concat(values[3] ?? 1);
}
function composite(foreground, background) {
  return foreground.slice(0, 3).map((channel, index) => channel * foreground[3] + background[index] * (1 - foreground[3]));
}
function luminance(color) {
  return color.slice(0, 3).reduce((sum, channel, index) => sum + [0.2126, 0.7152, 0.0722][index]
    * (channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4), 0);
}
function contrast(a, b) {
  const values = [luminance(a), luminance(b)].sort((x, y) => x - y);
  return (values[1] + 0.05) / (values[0] + 0.05);
}

test("flat primary and utility fills retain normal text contrast in all twelve themes", () => {
  const defaults = themeProperties(css.match(/:root\s*\{([^}]+)\}/)[1]);
  const themes = [["charcoal", defaults], ...[...css.matchAll(/body\[data-theme="([^"]+)"\]\s*\{([^}]+)\}/g)]
    .map(match => [match[1], { ...defaults, ...themeProperties(match[2]) }])];
  assert.equal(themes.length, 12);
  for (const [name, theme] of themes) {
    const text = rgba(theme["--text"]);
    assert.ok(contrast(rgba(theme["--text-soft"]), rgba(theme["--panel-elevated"])) >= 4.5, `${name}: soft label`);
    assert.ok(contrast(text, rgba(theme["--panel-elevated"])) >= 4.5, `${name}: utility label`);
    for (const surface of ["--bg", "--shell", "--panel", "--panel-elevated"]) {
      const fill = composite(rgba(theme["--point-soft"]), rgba(theme[surface]));
      assert.ok(contrast(text, fill) >= 4.5, `${name}: primary label over ${surface}`);
    }
  }
});


test("the radii stay those of dialogs and menus", () => {
  assert.match(css, /--radius-md: 10px;/);
  assert.match(css, /--radius-lg: 16px;/);
});

test("what colours code in the Paper theme can be read on the editor's background", () => {
  const paper = Object.assign(themeProperties(css.match(/:root\s*\{([^}]+)\}/)[1]),
    themeProperties(css.match(/body\[data-theme="paper"\]\s*\{([^}]+)\}/)[1]));
  const colors = {};
  for (const [, head, body] of css.matchAll(/([^{}]*\.token-[^{}]*)\{([^}]*)\}/g)) {
    const color = body.match(/(?:^|\s)color: ([^;]+);/)?.[1];
    if (color) for (const [, name] of head.matchAll(/\.(token-[\w-]+)/g)) colors[name] = paper[color.match(/^var\((--[\w-]+)/)?.[1]] ?? color;
  }
  assert.ok(Object.keys(colors).length > 25);
  const low = Object.entries(colors).map(([name, color]) => [name, contrast(rgba(color), rgba(paper["--panel-code"])).toFixed(2)])
    .filter(([, at]) => at < 4.5);
  assert.deepEqual(low, []);
});

// Its fill can have the wash of a colour or a finding in it.
test("the method, the status and the quiet text of a marked row can be read on its fill in all themes", () => {
  const defaults = themeProperties(css.match(/:root\s*\{([^}]+)\}/)[1]);
  const themes = [["charcoal", defaults], ...[...css.matchAll(/body\[data-theme="([^"]+)"\]\s*\{([^}]+)\}/g)]
    .map(match => [match[1], { ...defaults, ...themeProperties(match[2]) }])];
  const washes = [...css.matchAll(/^\.history-row\.(finding-tone|tagged)-\w+ \{ --row-\w+: (#\w+); \}/gm)].map(([, kind, color]) => [kind, rgba(color)]);
  assert.equal(washes.length, 12);
  washes.push(["plain", [0, 0, 0]]);
  const share = (selector) => Number(rule(selector).match(/color-mix\(in srgb, var\(--row-\w+\) (\d+)%, var\(--point-soft\)\)/)[1]) / 100;
  const shares = { "finding-tone": share(".history-row.has-finding.selected > td"), tagged: share('.history-row[class*="tagged-"].selected > td'), plain: 0 };
  const low = [];
  for (const [name, theme] of themes) {
    // `var(--a)`, or `color-mix(in srgb, var(--a) 60%, var(--b))`.
    const color = (value) => {
      const [, one, part = "100", other = one] = value.match(/^(?:color-mix\(in srgb, )?var\((--[\w-]+)\)(?: (\d+)%, var\((--[\w-]+)\)\))?$/);
      const [a, b] = [rgba(theme[one]), rgba(theme[other])];
      return a.map((channel, index) => channel * part / 100 + b[index] * (1 - part / 100));
    };
    const texts = {
      quiet: themeProperties(rule(".history-row.selected"))["--text-dim"] || "var(--text-dim)",
      ...Object.fromEntries([["ok", "success"], ["info", "info"], ["warn", "warning"], ["error", "danger"]].map(([tone, token]) =>
        [tone, css.match(new RegExp(`\\.status-pill-row\\.${tone} \\{ color: ([^;]+);`))?.[1] || `var(--${token})`])),
      ...Object.fromEntries([["is-get", "accent-strong"], ["is-post", "warning"], ["is-put", "info"], ["is-patch", "info"], ["is-delete", "danger"]].map(([method, token]) =>
        [method, css.match(new RegExp(`^\\.history-row\\.selected \\.method-pill\\.${method}[^{]*\\{ color: ([^;]+);`, "m"))?.[1] || `var(--${token})`])),
      ...Object.fromEntries(["critical", "high", "medium"].map((severity) =>
        [severity, css.match(new RegExp(`^\\.history-row\\.selected \\.severity-${severity} \\{ color: ([^;]+);`, "m"))?.[1] || `var(--severity-${severity})`])),
      tls: css.match(/^\.history-row\.selected \.tls-badge[^{]*\{ color: ([^;]+);/m) ? themeProperties(rule(".history-row.selected"))["--text-dim"] : "var(--text-soft)",
      more: (css.match(/^\.history-row\.selected \.note-more \{ color: ([^;]+);/m)?.[1] || "var(--point-text, var(--point))")
        .replace("var(--point-text, var(--point))", theme["--point-text"] ? "var(--point-text)" : "var(--point)"),
    };
    const point = rgba(theme["--point-soft"]);
    for (const [kind, wash] of washes) {
      const part = shares[kind], alpha = part + (1 - part) * point[3];
      const fill = [0, 1, 2].map(index => (part * wash[index] + (1 - part) * point[3] * point[index]) / alpha).concat(alpha);
      const ground = composite(fill, rgba(theme["--panel-elevated"]));
      for (const [text, value] of Object.entries(texts)) {
        // The badge of a severity has a fill of its own.
        const box = css.match(new RegExp(`^\\.severity-${text} \\{[^}]*background: (rgba[^;]+);`, "m"))?.[1];
        const at = contrast(color(value), box ? composite(rgba(box), ground) : ground);
        if (at < 4.5) low.push(`${name} ${kind} ${text} ${at.toFixed(2)}`);
      }
    }
  }
  assert.deepEqual(low, []);
});

test("an id in a path can be read in the APIs of the map, also on the row under the pointer", () => {
  assert.match(css, /^\.service-map-path-id \{ color: var\(--token-url-color\); \}$/m);
  const defaults = themeProperties(css.match(/:root\s*\{([^}]+)\}/)[1]);
  const low = [];
  for (const [, name, block] of css.matchAll(/body\[data-theme="([^"]+)"\]\s*\{([^}]+)\}/g)) {
    const theme = { ...defaults, ...themeProperties(block) };
    const shell = rgba(theme["--shell"]);
    for (const ground of [shell, composite(rgba(theme["--point-soft"]), shell)]) {
      const at = contrast(rgba(theme["--token-url-color"]), ground);
      if (at < 4.5) low.push(`${name} ${at.toFixed(2)}`);
    }
  }
  assert.deepEqual(low, []);
});
