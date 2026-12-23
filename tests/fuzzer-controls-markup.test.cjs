// Static markup contracts only. No application, network, payload execution or backend is loaded.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const html = fs.readFileSync(path.join(__dirname, '../web/index.html'), 'utf8');
const css = fs.readFileSync(path.join(__dirname, '../web/styles.css'), 'utf8');
const fuzzer = html.slice(html.indexOf('<section class="fuzzer-shell'), html.indexOf('<section class="sequence-shell'));
const tags = [...fuzzer.matchAll(/<([a-z][\w-]*)\b([^>]*?)(\/?)>/gi)].map(([, tag, source]) => {
  const attrs = {};
  for (const [, key, value] of source.matchAll(/([\w-]+)(?:="([^"]*)")?/g)) attrs[key] = value ?? '';
  return { tag, attrs };
});
function byId(id) {
  const matches = tags.filter(node => node.attrs.id === id);
  assert.equal(matches.length, 1, `Expected exactly one Fuzzer element #${id}`);
  return matches[0];
}
function values(id) {
  const contents = fuzzer.match(new RegExp(`<select[^>]*id="${id}"[^>]*>([\\s\\S]*?)<\\/select>`))?.[1];
  assert.ok(contents, `Missing select #${id}`);
  return [...contents.matchAll(/<option value="([^"]*)"/g)].map(([, value]) => value);
}

test('result keyboard help is concise, read out and linked consistently to the focusable shell', () => {
  const hint = byId('fuzzerResultKeyboardHelp');
  assert.equal(hint.tag, 'span');
  assert.deepEqual(hint.attrs, { class: 'fuzzer-help', id: 'fuzzerResultKeyboardHelp' });
  assert.equal((html.match(/\bid="fuzzerResultKeyboardHelp"/g) || []).length, 1);
  const text = '↑/↓ select · Enter reopens selected details.';
  assert.match(fuzzer, new RegExp(`<span class="fuzzer-help" id="fuzzerResultKeyboardHelp">${text}</span>`));
  const shell = tags.filter(node => node.attrs['aria-describedby'] === 'fuzzerResultKeyboardHelp');
  assert.equal(shell.length, 1);
  assert.equal(shell[0].attrs.class, 'history-table-shell');
  assert.equal(shell[0].attrs.title, text);
  assert.equal(shell[0].attrs.style, 'flex:1;min-height:0;overflow:auto');
  const status = fuzzer.slice(fuzzer.indexOf('<div class="fuzzer-result-status"'), fuzzer.indexOf('<table class="mini-table fuzzer-results-table">'));
  assert.match(status, /id="fuzzerResultKeyboardHelp"/);
  assert.match(css, /#fuzzerResultKeyboardHelp \{[^}]*clip: rect\(0, 0, 0, 0\);/);
  assert.match(css, /\.fuzzer-result-status\s*\{[^}]*flex-wrap:\s*wrap;/);
  assert.match(css, /\.fuzzer-shell\.fuzzer-results-empty \.fuzzer-results-card > \.fuzzer-result-status/);
});

const buttons = ['resetFuzzerButton', 'stopFuzzerButton', 'startFuzzerButton', 'fuzzerMarkSelectionButton', 'fuzzerRemoveMarkerButton', 'fuzzerClearMarkersButton', 'fuzzerUndoMarkerButton',
  'fuzzerMarkCandidateButton', 'fuzzerImportPayloadButton', 'fuzzerApplyPresetButton', 'fuzzerGenerateRangeButton',
  'fuzzerCompareBaseButton', 'fuzzerCompareButton', 'fuzzerRefreshRunsButton', 'fuzzerViewRunButton', 'fuzzerReuseRunButton'];
const labeledControls = ['fuzzerCandidateSelect', 'fuzzerAttackType', 'fuzzerTransportSelect', 'fuzzerConcurrency', 'fuzzerUrlEncode', 'fuzzerPayloadImportMode', 'fuzzerPayloadPreset',
  'fuzzerRangeStart', 'fuzzerRangeEnd', 'fuzzerRangeStep', 'fuzzerPayloadsEditor', 'fuzzerResultStatus',
  'fuzzerResultMinBytes', 'fuzzerResultMaxBytes', 'fuzzerResultMinMs', 'fuzzerResultMaxMs',
  'fuzzerResultSort', 'fuzzerResultDirection', 'fuzzerSavedRunSelect'];

test('Fuzzer controls retain unique IDs and keyboard-native button actions', () => {
  for (const id of buttons) {
    assert.equal(byId(id).tag, 'button');
    assert.equal(byId(id).attrs.type, 'button');
    assert.equal((html.match(new RegExp(`\\bid="${id}"`, 'g')) || []).length, 1);
  }
  for (const id of labeledControls) {
    byId(id);
    assert.ok(tags.some(node => node.tag === 'label' && node.attrs.for === id), `Missing label for #${id}`);
  }
  for (const node of tags) assert.notEqual(node.attrs.tabindex, '-1', `${node.attrs.id} cannot be removed from keyboard navigation`);
});

test('payload controls declare append default, exact presets and accessible file picker', () => {
  assert.deepEqual(values('fuzzerPayloadImportMode'), ['append', 'replace']);
  assert.match(fuzzer, /<option value="append" selected>Append<\/option>/);
  assert.match(fuzzer, /<option value="replace">Replace<\/option>/);
  assert.match(fuzzer, /<label class="compact-field fuzzer-import-mode" for="fuzzerPayloadImportMode">\s*<span[^>]*>List action<\/span>/);
  assert.deepEqual(values('fuzzerPayloadPreset'), ['text-boundaries', 'number-boundaries']);
  assert.equal(byId('fuzzerPayloadFile').attrs.type, 'file');
  assert.ok('hidden' in byId('fuzzerPayloadFile').attrs);
  assert.ok(byId('fuzzerPayloadFile').attrs['aria-label']);
  assert.equal(byId('fuzzerImportPayloadButton').attrs['aria-controls'], 'fuzzerPayloadFile');
  for (const id of ['fuzzerRangeStart', 'fuzzerRangeEnd', 'fuzzerRangeStep']) assert.equal(byId(id).attrs.type, 'number');
  assert.equal(byId('fuzzerPayloadsEditor').attrs['aria-describedby'], 'fuzzerPayloadHelp');
  assert.match(fuzzer, /Spaces kept · blank lines = empty payloads · final newline ignored/);
});

test('Transport is a labeled native HTTP/HTTPS selector beside the destination with visible contextual help', () => {
  assert.deepEqual(values('fuzzerTransportSelect'), ['https', 'http']);
  assert.equal(byId('fuzzerTransportSelect').attrs['aria-describedby'], 'fuzzerTransportHelp fuzzerTargetSummary');
  assert.ok('disabled' in byId('fuzzerTransportSelect').attrs);
  assert.equal(disclosureDepthAt('fuzzerTransportSelect'), 0);
  assert.equal(disclosureDepthAt('fuzzerTransportHelp'), 0);
  assert.ok(fuzzer.indexOf('id="fuzzerTransportSelect"') < fuzzer.indexOf('id="fuzzerTargetSummary"'));
});

test('preflight names the two ways payloads fill positions, and a running attack can be stopped', () => {
  assert.match(fuzzer, /Sniper · one at a time/);
  assert.match(fuzzer, /Battering ram · all positions/);
  assert.deepEqual(values('fuzzerAttackType'), ['sniper', 'battering_ram']);
  assert.match(fuzzer, /<button class="secondary-action hidden" id="stopFuzzerButton" type="button" aria-describedby="fuzzerStopStatus">Stop<\/button>/);
  for (const id of ['fuzzerPreflightSummary', 'fuzzerPreflightNotice']) assert.equal(byId(id).attrs.role, 'status');
  assert.equal(byId('fuzzerPreviewSamples').tag, 'div');
  assert.match(fuzzer, /<details[^>]*fuzzer-preview-disclosure[^>]*>\s*<summary>Preview requests<\/summary>[\s\S]*?<div id="fuzzerPreviewSamples"/);
  assert.doesNotMatch(fuzzer, /<progress\b/i);
  // Status and next step share one line; what there is not yet to show waits.
  assert.match(css, /\.fuzzer-preflight \{[^}]*display: flex;[^}]*flex-wrap: wrap;/);
  for (const id of ['fuzzerValueRow', 'fuzzerPreviewDisclosure']) assert.match(byId(id).attrs.class, /\bhidden\b/);
});

test('result filters, comparison and saved run controls match JS contracts', () => {
  assert.deepEqual(values('fuzzerResultStatus'), ['all', 'error', '2xx', '3xx', '4xx', '5xx']);
  assert.deepEqual(values('fuzzerResultSort'), ['index', 'payload', 'status', 'bytes', 'duration']);
  assert.deepEqual(values('fuzzerResultDirection'), ['asc', 'desc']);
  for (const id of ['fuzzerResultMinBytes', 'fuzzerResultMaxBytes', 'fuzzerResultMinMs', 'fuzzerResultMaxMs']) {
    assert.equal(byId(id).attrs.type, 'number');
    assert.equal(byId(id).attrs.min, '0');
  }
  for (const id of ['fuzzerCompareBaseButton', 'fuzzerCompareButton', 'fuzzerViewRunButton', 'fuzzerReuseRunButton']) {
    assert.ok('disabled' in byId(id).attrs, `#${id} must wait for a selected result or run`);
  }
  assert.equal(byId('fuzzerResultFilterCount').attrs.role, 'status');
  assert.equal(byId('fuzzerSavedRunNotice').attrs.role, 'status');
  assert.match(fuzzer, /<summary>Saved runs<\/summary>/);
});

test('helpers load before app and disclosures keep bounded responsive controls', () => {
  const helper = html.indexOf('<script src="/fuzzer-workflow.js" defer></script>');
  assert.ok(helper >= 0 && helper < html.indexOf('<script src="/app.js" defer></script>'));
  for (const node of tags.filter(node => node.tag === 'details')) assert.ok(!('open' in node.attrs));
  assert.match(css, /\.fuzzer-disclosure-body\s*\{[^}]*max-height:[^}]*overflow: auto;/s);
  assert.match(css, /\.fuzzer-top-row \.editor-panel\s*\{[^}]*min-height: 80px;/s);
  assert.match(css, /@media \(max-width: 620px\)\s*\{[\s\S]*\.fuzzer-filter-grid/);
  assert.match(css, /\.fuzzer-disclosure > summary:focus-visible/);
});

test('helper script has an embedded API route and is loaded before app initialization', () => {
  const api = fs.readFileSync(path.join(__dirname, '../src/api.rs'), 'utf8');
  assert.match(api, /\.route\("\/fuzzer-workflow\.js", get\(fuzzer_workflow_js\)\)/);
  assert.match(api, /include_str!\("\.\.\/web\/fuzzer-workflow\.js"\)/);
});

function disclosureDepthAt(id) {
  const prefix = fuzzer.slice(0, fuzzer.indexOf(`id="${id}"`));
  return [...prefix.matchAll(/<details\b[^>]*>|<\/details>/g)].reduce((depth, [tag]) => depth + (tag.startsWith('</') ? -1 : 1), 0);
}
test('common value and file actions and payload guidance are immediate while advanced tools stay collapsed', () => {
  for (const id of ['fuzzerPayloadImportMode', 'fuzzerMarkSelectionButton', 'fuzzerRemoveMarkerButton', 'fuzzerClearMarkersButton', 'fuzzerImportPayloadButton', 'startFuzzerButton', 'fuzzerPayloadHelp']) {
    assert.equal(disclosureDepthAt(id), 0, `${id} should not require opening a disclosure`);
  }
  for (const id of ['fuzzerCandidateSelect', 'fuzzerMarkCandidateButton', 'fuzzerConcurrency', 'fuzzerUrlEncode', 'fuzzerPayloadPreset', 'fuzzerRangeStart', 'fuzzerPreviewNotes']) {
    assert.equal(disclosureDepthAt(id), 1, `${id} should remain in a closed disclosure`);
  }
  assert.doesNotMatch(fuzzer, /Send a captured request to Fuzzer, mark positions, load payloads/);
  assert.match(fuzzer, /placeholder="One replacement value per line"/);
});

test('active-filter indication remains in summary and one-click clearing is outside closed details', () => {
  assert.equal(byId('fuzzerResultFilterSummary').tag, 'summary');
  assert.equal(byId('fuzzerResultFilterBadge').tag, 'span');
  assert.match(byId('fuzzerResultFilterBadge').attrs.class, /\bhidden\b/);
  assert.equal(byId('fuzzerClearResultFiltersButton').tag, 'button');
  assert.equal(byId('fuzzerClearResultFiltersButton').attrs.type, 'button');
  assert.equal(disclosureDepthAt('fuzzerClearResultFiltersButton'), 0);
  assert.match(byId('fuzzerClearResultFiltersButton').attrs.class, /\bhidden\b/);
});

test('payload import has a compact local live status connected to its trigger', () => {
  assert.equal(byId('fuzzerPayloadImportStatus').attrs.role, 'status');
  assert.equal(byId('fuzzerPayloadImportStatus').attrs['aria-live'], 'polite');
  assert.match(byId('fuzzerPayloadImportStatus').attrs.class, /\bhidden\b/);
  assert.equal(byId('fuzzerImportPayloadButton').attrs['aria-describedby'], 'fuzzerPayloadImportStatus');
  assert.equal(disclosureDepthAt('fuzzerPayloadImportStatus'), 0);
  assert.match(css, /#fuzzerPayloadImportStatus\.fuzzer-notice-error/);
});

test('Stop has a hidden compact live error status with matching error styling', () => {
  assert.equal(byId('fuzzerStopStatus').attrs.role, 'status');
  assert.equal(byId('fuzzerStopStatus').attrs['aria-live'], 'polite');
  assert.match(byId('fuzzerStopStatus').attrs.class, /\bhidden\b/);
  assert.match(byId('fuzzerStopStatus').attrs.class, /\bfuzzer-notice-error\b/);
  assert.equal(byId('stopFuzzerButton').attrs['aria-describedby'], 'fuzzerStopStatus');
  assert.equal(disclosureDepthAt('fuzzerStopStatus'), 0);
  assert.match(css, /#fuzzerStopStatus\.fuzzer-notice-error\s*\{[^}]*color:/s);
});


test('targeted removal is distinct from clear-all and included in Undo description', () => {
  assert.ok('disabled' in byId('fuzzerRemoveMarkerButton').attrs);
  assert.match(byId('fuzzerRemoveMarkerButton').attrs.title, /selected value; keep the value/);
  assert.match(byId('fuzzerClearMarkersButton').attrs.title, /keeping their original values/);
  assert.match(byId('fuzzerUndoMarkerButton').attrs.title, /Add, Remove or Clear/);
});

// Structural ownership is checked independently of whitespace/indentation.
function ancestorNodesAt(id) {
  const stack = [];
  const voidTags = new Set(['input', 'br', 'hr', 'img', 'meta', 'link']);
  for (const match of fuzzer.matchAll(/<(\/?)([a-z][\w-]*)\b([^>]*?)(\/?)>/gi)) {
    const [, close, tag, attrs, selfClose] = match;
    if (close) { assert.equal(stack.pop()?.tag, tag, `Unbalanced ${tag}`); continue; }
    if (new RegExp(`\\bid="${id}"`).test(attrs)) return stack;
    if (!selfClose && !voidTags.has(tag)) stack.push({ tag, attrs });
  }
  assert.fail(`Missing #${id}`);
}
function inCard(id, name) {
  return ancestorNodesAt(id).some(node => node.tag === 'section' && node.attrs.includes(name));
}

test('value helper is a candidate-hidden closed disclosure beside the Request editor', () => {
  assert.equal(byId('fuzzerValueRow').tag, 'details');
  assert.ok(!('open' in byId('fuzzerValueRow').attrs));
  assert.match(byId('fuzzerValueRow').attrs.class, /\bhidden\b/);
  for (const id of ['fuzzerValueRow', 'fuzzerCandidateSelect', 'fuzzerMarkCandidateButton']) {
    assert.equal(inCard(id, 'fuzzer-template-card'), true, id);
  }
  assert.match(fuzzer, /id="fuzzerValueRow"[^>]*>\s*<summary>Choose a value<\/summary>/);
});

test('existing generators remain in a closed Payloads-local disclosure', () => {
  assert.equal(byId('fuzzerPayloadTools').tag, 'details');
  assert.ok(!('open' in byId('fuzzerPayloadTools').attrs));
  for (const id of ['fuzzerPayloadPreset', 'fuzzerApplyPresetButton', 'fuzzerRangeStart', 'fuzzerRangeEnd', 'fuzzerRangeStep', 'fuzzerGenerateRangeButton']) {
    assert.equal(inCard(id, 'fuzzer-payloads-card'), true, id);
    assert.equal(disclosureDepthAt(id), 1);
  }
  assert.match(fuzzer, /id="fuzzerPayloadTools"[^>]*>\s*<summary>Generate payloads<\/summary>/);
});

test('manual payload input names replacement values without opening a generator', () => {
  assert.match(fuzzer, /<div class="fuzzer-payload-input-bar">/);
  assert.match(fuzzer, /<h2><label for="fuzzerPayloadsEditor">Payloads<\/label><\/h2>/);
  assert.equal(disclosureDepthAt('fuzzerPayloadsEditor'), 0);
  assert.equal(byId('fuzzerPayloadsEditor').tag, 'textarea');
  assert.equal(byId('fuzzerPayloadsEditor').attrs.placeholder, 'One replacement value per line');
  assert.equal(byId('fuzzerPayloadsEditor').attrs.spellcheck, 'false');
});

test('payload whitespace guidance stays outside the generator after the editor and remains its accessible description', () => {
  const help = byId('fuzzerPayloadHelp');
  assert.equal(inCard('fuzzerPayloadHelp', 'fuzzer-payloads-card'), true);
  assert.equal(disclosureDepthAt('fuzzerPayloadHelp'), 0, 'pasted text needs the same guidance as generated payloads');
  assert.equal(help.tag, 'p');
  assert.match(help.attrs.class, /\bfuzzer-help\b/);
  assert.match(help.attrs.class, /\bfuzzer-editor-help\b/);
  assert.ok(!('hidden' in help.attrs)); assert.ok(!('tabindex' in help.attrs));
  assert.notEqual(help.attrs['aria-hidden'], 'true');
  assert.equal(byId('fuzzerPayloadsEditor').attrs['aria-describedby'], help.attrs.id);
  assert.match(fuzzer, /<textarea id="fuzzerPayloadsEditor"[^>]*><\/textarea>\s*<\/div>\s*<p class="fuzzer-help fuzzer-editor-help" id="fuzzerPayloadHelp">Spaces kept · blank lines = empty payloads · final newline ignored<\/p>/);
  assert.ok(fuzzer.indexOf('id="fuzzerPayloadsEditor"') < fuzzer.indexOf('id="fuzzerPayloadHelp"'), 'the input must precede the explanatory text at short heights');
});

test('visible payload guidance uses compact wrapping help without reducing editor minimums or adding a scroller', () => {
  assert.match(css, /\.fuzzer-shell \.fuzzer-help\s*\{[^}]*font-size: var\(--font-xs\);[^}]*line-height: 1\.5;[^}]*overflow-wrap: anywhere;/);
  assert.match(css, /\.fuzzer-shell \.fuzzer-editor-help\s*\{[^}]*flex: 0 0 auto;[^}]*padding: 6px 10px;/);
  assert.match(css, /\.fuzzer-payload-input-bar\s*\{[^}]*flex-wrap: wrap;/);
  assert.match(css, /\.fuzzer-top-row \.editor-panel\s*\{[^}]*flex: 1 0 80px;[^}]*min-height: 80px;/);
  const narrow = css.slice(css.indexOf('@media (max-width: 900px)'));
  assert.match(narrow, /\.fuzzer-top-row \.editor-panel\s*\{[^}]*min-height: 100px;/);
  assert.match(css, /\.fuzzer-top-row > \.fuzzer-template-card,\s*\.fuzzer-top-row > \.fuzzer-payloads-card\s*\{[^}]*overflow: auto;/);
});

test('only execution settings remain in Options and local helpers share one card scroller', () => {
  for (const id of ['fuzzerConcurrency', 'fuzzerUrlEncode']) {
    assert.equal(ancestorNodesAt(id).some(node => node.attrs.includes('fuzzer-options')), true);
  }
  for (const id of ['fuzzerCandidateSelect', 'fuzzerPayloadPreset', 'fuzzerRangeStart']) {
    assert.equal(ancestorNodesAt(id).some(node => node.attrs.includes('fuzzer-options')), false);
  }
  assert.match(css, /\.fuzzer-value-tools \.fuzzer-quick-controls\s*\{[^}]*padding: 0;[^}]*border: 0;/);
  assert.match(css, /\.fuzzer-control-disclosure\s*\{[^}]*flex: 0 0 auto;/);
  assert.match(css, /\.fuzzer-top-row \.fuzzer-control-disclosure > \.fuzzer-disclosure-body\s*\{[^}]*max-height: none;[^}]*overflow: visible;/);
  assert.match(css, /\.fuzzer-top-row > \.fuzzer-template-card,\s*\.fuzzer-top-row > \.fuzzer-payloads-card\s*\{[^}]*overflow: auto;/);
});


test('setup follows request and payload inputs, then run controls, then results', () => {
  const request = fuzzer.indexOf('id="fuzzerRequestCM"');
  const payloads = fuzzer.indexOf('id="fuzzerPayloadsEditor"');
  const run = fuzzer.indexOf('id="startFuzzerButton"');
  const results = fuzzer.indexOf('fuzzer-results-card');
  assert.ok(request < payloads && payloads < run && run < results);
  assert.equal(inCard('fuzzerTransportSelect', 'fuzzer-template-card'), true);
  assert.equal(inCard('fuzzerTargetSummary', 'fuzzer-template-card'), true);
  assert.equal(inCard('fuzzerTransportHelp', 'fuzzer-template-card'), true);
  assert.equal(ancestorNodesAt('startFuzzerButton').some(node => node.attrs.includes('fuzzer-layout')), true);
  assert.doesNotMatch(fuzzer, /A position is a value marked as|View results keeps your current draft/);
  assert.match(css, /\.fuzzer-layout > \.fuzzer-workflow-header\s*\{[^}]*flex: 0 0 auto;/);
});


test('the shared list action sits in the Payloads header above file and generator controls', () => {
  assert.match(css, /\.fuzzer-shell \{ grid-template-rows: minmax\(0, 1fr\); \}/);
  assert.ok(ancestorNodesAt('fuzzerPayloadImportMode').some(node => node.tag === 'header' && node.attrs.includes('panel-toolbar')));
  assert.equal(inCard('fuzzerPayloadImportMode', 'fuzzer-payloads-card'), true);
  for (const id of ['fuzzerImportPayloadButton', 'fuzzerPayloadTools', 'fuzzerApplyPresetButton', 'fuzzerGenerateRangeButton']) {
    assert.ok(fuzzer.indexOf('id="fuzzerPayloadImportMode"') < fuzzer.indexOf(`id="${id}"`));
    assert.equal(inCard(id, 'fuzzer-payloads-card'), true);
  }
  assert.match(css, /\.fuzzer-payloads-card > \.panel-toolbar \{ flex-wrap: wrap; \}/);
  assert.doesNotMatch(fuzzer, /On import|Applies to imported files/);
});
