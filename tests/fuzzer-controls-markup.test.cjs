// Static markup contracts only. No application, network, payload execution or backend is loaded.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const html = fs.readFileSync(path.join(__dirname, '../web/index.html'), 'utf8');
const css = fs.readFileSync(path.join(__dirname, '../web/styles.css'), 'utf8').replace(/\r\n/g, '\n');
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
  assert.deepEqual(hint.attrs, { id: 'fuzzerResultKeyboardHelp' });
  assert.equal((html.match(/\bid="fuzzerResultKeyboardHelp"/g) || []).length, 1);
  const text = '↑/↓ select · Enter reopens selected details.';
  assert.match(fuzzer, new RegExp(`<span id="fuzzerResultKeyboardHelp">${text}</span>`));
  const shell = tags.filter(node => node.attrs['aria-describedby'] === 'fuzzerResultKeyboardHelp');
  assert.equal(shell.length, 1);
  assert.equal(shell[0].attrs.class, 'history-table-shell');
  assert.ok(!('title' in shell[0].attrs), 'no hint over every row');
  assert.equal(shell[0].attrs.style, 'flex:1;min-height:0;overflow:auto');
  assert.match(css, /#fuzzerResultKeyboardHelp \{[^}]*clip: rect\(0, 0, 0, 0\);/);
  assert.match(css, /\.fuzzer-result-status\s*\{[^}]*flex-wrap:\s*wrap;/);
  assert.match(css, /\.fuzzer-shell\.fuzzer-results-empty \.fuzzer-results-card > \.fuzzer-result-status/);
});

const buttons = ['resetFuzzerButton', 'stopFuzzerButton', 'startFuzzerButton', 'fuzzerMarkSelectionButton', 'fuzzerClearMarkersButton', 'fuzzerDetailClose',
  'fuzzerMarkCandidateButton', 'fuzzerImportPayloadButton', 'fuzzerApplyPresetButton', 'fuzzerGenerateRangeButton',
  'fuzzerCompareButton', 'fuzzerShowRunningButton',
  'fuzzerPreviewDisclosure', 'fuzzerOptionsButton', 'fuzzerResultFilterSummary', 'fuzzerSavedRunsButton'];
const labeledControls = ['fuzzerCandidateSelect', 'fuzzerAttackType', 'fuzzerTransportSelect', 'fuzzerConcurrency', 'fuzzerUrlEncode', 'fuzzerPayloadPreset',
  'fuzzerRangeStart', 'fuzzerRangeEnd', 'fuzzerRangeStep', 'fuzzerPayloadsEditor', 'fuzzerResultStatus',
  'fuzzerResultMinBytes', 'fuzzerResultMaxBytes', 'fuzzerResultMinMs', 'fuzzerResultMaxMs'];

test('Fuzzer controls retain unique IDs and keyboard-native button actions', () => {
  for (const id of buttons) {
    assert.equal(byId(id).tag, 'button');
    assert.equal(byId(id).attrs.type, 'button');
    assert.equal((html.match(new RegExp(`\\bid="${id}"`, 'g')) || []).length, 1);
  }
  for (const id of labeledControls) {
    assert.ok(byId(id).attrs['aria-label'] || tags.some(node => node.tag === 'label' && node.attrs.for === id), `Missing label for #${id}`);
  }
  for (const node of tags) assert.notEqual(node.attrs.tabindex, '-1', `${node.attrs.id} cannot be removed from keyboard navigation`);
});

test('payload controls have exact presets and an accessible file picker', () => {
  assert.deepEqual(values('fuzzerPayloadPreset'), ['text-boundaries', 'number-boundaries']);
  assert.equal(byId('fuzzerPayloadFile').attrs.type, 'file');
  assert.ok('hidden' in byId('fuzzerPayloadFile').attrs);
  assert.ok(byId('fuzzerPayloadFile').attrs['aria-label']);
  assert.equal(byId('fuzzerImportPayloadButton').attrs['aria-controls'], 'fuzzerPayloadFile');
  for (const id of ['fuzzerRangeStart', 'fuzzerRangeEnd', 'fuzzerRangeStep']) assert.equal(byId(id).attrs.type, 'number');
  // What a blank line means is on the editor itself, not in a line below it.
  assert.match(byId('fuzzerPayloadsEditor').attrs.title, /An empty line is an empty payload/);
});

test('Transport is a labeled native HTTP/HTTPS selector beside the destination with visible contextual help', () => {
  assert.deepEqual(values('fuzzerTransportSelect'), ['https', 'http']);
  assert.equal(byId('fuzzerTransportSelect').attrs['aria-describedby'], 'fuzzerTransportHelp');
  assert.ok('disabled' in byId('fuzzerTransportSelect').attrs);
  assert.equal(disclosureDepthAt('fuzzerTransportSelect'), 0);
  assert.equal(disclosureDepthAt('fuzzerTransportHelp'), 0);
  assert.ok(fuzzer.indexOf('id="fuzzerTransportSelect"') < fuzzer.indexOf('id="fuzzerHostInput"'));
});

test('preflight names the ways payloads fill positions, one of them only with two positions, and a running attack can be stopped', () => {
  assert.match(fuzzer, /Sniper · one at a time/);
  assert.match(fuzzer, /Battering ram · all positions/);
  assert.deepEqual(values('fuzzerAttackType'), ['sniper', 'battering_ram', 'pitchfork']);
  assert.match(fuzzer, /<option value="pitchfork" hidden>Pitchfork · one list per position</);
  assert.match(fuzzer, /<button class="secondary-action hidden" id="stopFuzzerButton" type="button" aria-describedby="fuzzerStopStatus">Stop<\/button>/);
  for (const id of ['fuzzerPreflightSummary', 'fuzzerPreflightNotice']) assert.equal(byId(id).attrs.role, 'status');
  assert.equal(byId('fuzzerPreviewSamples').tag, 'div');
  assert.doesNotMatch(fuzzer, /<progress\b/i);
  // Status and next step share one line; what there is not yet to show waits.
  assert.match(css, /\.fuzzer-preflight \{[^}]*display: flex;[^}]*flex-wrap: wrap;/);
  for (const id of ['fuzzerValueRow', 'fuzzerPreviewDisclosure', 'fuzzerPreviewBody']) assert.match(byId(id).attrs.class, /\bhidden\b/);
});

test('result filters, comparison and saved run controls match JS contracts', () => {
  assert.deepEqual(values('fuzzerResultStatus'), ['all', 'error', '2xx', '3xx', '4xx', '5xx']);
  const heads = [...fuzzer.matchAll(/<th class="table-sortable[^"]*" data-sort="(\w+)"/g)].map(([, key]) => key);
  assert.deepEqual(heads, ['index', 'payload', 'status', 'duration', 'bytes', 'odd']);
  for (const id of ['fuzzerResultMinBytes', 'fuzzerResultMaxBytes', 'fuzzerResultMinMs', 'fuzzerResultMaxMs']) {
    assert.equal(byId(id).attrs.type, 'number');
    assert.equal(byId(id).attrs.min, '0');
  }
  for (const id of ['fuzzerCompareButton', 'fuzzerShowRunningButton']) assert.match(byId(id).attrs.class, /\bhidden\b/);
  assert.match(html, /data-pane-action="compare-set-base"[\s\S]*?data-pane-action="compare-with-base"/);
  assert.equal(byId('fuzzerResultFilterCount').attrs.role, 'status');
  assert.equal(byId('fuzzerSavedRunNotice').attrs.role, 'status');
  assert.equal(byId('fuzzerSavedRunsButton').attrs['aria-haspopup'], 'menu');
});

test('what a button in the rows of Run and Results opens is closed at first and stands under its row', () => {
  for (const [button, part, row] of [['fuzzerPreviewDisclosure', 'fuzzerPreviewBody', 'fuzzer-header-row'],
    ['fuzzerOptionsButton', 'fuzzerOptions', 'fuzzer-header-row'], ['fuzzerResultFilterSummary', 'fuzzerResultFilters', 'panel-toolbar']]) {
    assert.deepEqual([byId(button).attrs['aria-expanded'], byId(button).attrs['aria-controls']], ['false', part]);
    assert.ok('hidden' in byId(part).attrs);
    assert.equal(ancestorNodesAt(button).some(node => node.attrs.includes(row)), true);
    assert.ok(fuzzer.indexOf(`id="${button}"`) < fuzzer.indexOf(`id="${part}"`));
    assert.equal(ancestorNodesAt(part).some(node => node.attrs.includes(row)), false);
  }
});

test('helpers load before app and disclosures keep bounded responsive controls', () => {
  const helper = html.indexOf('<script src="/fuzzer-workflow.js" defer></script>');
  assert.ok(helper >= 0 && helper < html.indexOf('<script src="/app.js" defer></script>'));
  for (const node of tags.filter(node => node.tag === 'details')) assert.ok(!('open' in node.attrs));
  assert.match(css, /\.fuzzer-disclosure-body\s*\{[^}]*max-height:[^}]*overflow: auto;/s);
  assert.match(css, /\.fuzzer-top-row \.editor-panel\s*\{[^}]*min-height: 80px;/s);
  assert.match(css, /@container workspace \(max-width: 560px\)\s*\{[\s\S]*\.fuzzer-filter-grid/);
  assert.match(css, /\.fuzzer-disclosure > summary:focus-visible/);
});

function disclosureDepthAt(id) {
  return ancestorNodesAt(id).filter(node => node.tag === 'details' || /\shidden(?=\s|$)/.test(node.attrs.replace(/"[^"]*"/g, ''))).length;
}
test('common value and file actions and payload guidance are immediate while advanced tools stay collapsed', () => {
  for (const id of ['fuzzerMarkSelectionButton', 'fuzzerClearMarkersButton', 'fuzzerImportPayloadButton', 'startFuzzerButton']) {
    assert.equal(disclosureDepthAt(id), 0, `${id} should not require opening a disclosure`);
  }
  for (const id of ['fuzzerCandidateSelect', 'fuzzerMarkCandidateButton', 'fuzzerConcurrency', 'fuzzerUrlEncode', 'fuzzerPayloadPreset', 'fuzzerRangeStart', 'fuzzerPreviewNotes']) {
    assert.equal(disclosureDepthAt(id), 1, `${id} should remain in a closed disclosure`);
  }
  assert.doesNotMatch(fuzzer, /Send a captured request to Fuzzer, mark positions, load payloads/);
  assert.match(fuzzer, /placeholder="One replacement value per line"/);
});

test('active-filter indication remains on the button and one-click clearing is outside what it opens', () => {
  assert.equal(ancestorNodesAt('fuzzerResultFilterBadge').at(-1).attrs.includes('id="fuzzerResultFilterSummary"'), true);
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


test('one button marks a value; Clear waits for marks and says that the values stay', () => {
  assert.match(byId('fuzzerMarkSelectionButton').attrs.title, /Mark the selection/);
  assert.match(byId('fuzzerClearMarkersButton').attrs.class, /\bhidden\b/);
  assert.match(byId('fuzzerClearMarkersButton').attrs.title, /keep the values/);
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
  // Its actions are in its heading, as the request's are.
  assert.match(fuzzer, /id="fuzzerPayloadCount">[^<]*<\/span>\s*<div class="toolbar-actions">[\s\S]*?id="fuzzerImportPayloadButton"[\s\S]*?<\/header>/);
  assert.match(fuzzer, /<h2><label for="fuzzerPayloadsEditor">Payloads<\/label><\/h2>/);
  assert.equal(disclosureDepthAt('fuzzerPayloadsEditor'), 0);
  assert.equal(byId('fuzzerPayloadsEditor').tag, 'textarea');
  assert.equal(byId('fuzzerPayloadsEditor').attrs.placeholder, 'One replacement value per line');
  assert.equal(byId('fuzzerPayloadsEditor').attrs.spellcheck, 'false');
});

test('help wraps, and the editors keep their least height', () => {
  assert.match(css, /\.fuzzer-shell \.fuzzer-help\s*\{[^}]*font-size: var\(--font-xs\);[^}]*line-height: 1\.5;[^}]*overflow-wrap: anywhere;/);
  assert.match(css, /\.fuzzer-top-row \.editor-panel\s*\{[^}]*flex: 1 0 80px;[^}]*min-height: 80px;/);
  const narrow = css.slice(css.indexOf('@container workspace (max-width: 640px) {\n  .fuzzer-top-row'));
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
  assert.equal(inCard('fuzzerHostInput', 'fuzzer-template-card'), true);
  assert.equal(inCard('fuzzerTransportHelp', 'fuzzer-template-card'), true);
  assert.equal(ancestorNodesAt('startFuzzerButton').some(node => node.attrs.includes('fuzzer-layout')), true);
  assert.doesNotMatch(fuzzer, /A position is a value marked as|View results keeps your current draft/);
  assert.match(css, /\.fuzzer-layout > \.fuzzer-workflow-header\s*\{[^}]*flex: 0 0 auto;/);
});


test('the file and the generators sit in the Payloads pane', () => {
  assert.match(css, /\.fuzzer-shell \{ grid-template-rows: minmax\(0, 1fr\); \}/);
  assert.ok(ancestorNodesAt('fuzzerImportPayloadButton').some(node => node.tag === 'header' && node.attrs.includes('panel-toolbar')));
  for (const id of ['fuzzerImportPayloadButton', 'fuzzerPayloadTools', 'fuzzerApplyPresetButton', 'fuzzerGenerateRangeButton']) {
    assert.equal(inCard(id, 'fuzzer-payloads-card'), true);
  }
  assert.match(css, /\.fuzzer-payloads-card > \.panel-toolbar \{ flex-wrap: wrap; justify-content: flex-start; \}/);
  assert.doesNotMatch(fuzzer, /On import|Applies to imported files/);
});
