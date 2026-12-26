// Pure production-function fixtures. All requests and run responses stay in memory.
const assert = require('node:assert/strict');
const test = require('node:test');
const { loadFunctions } = require('./frontend-test-helpers.cjs');
const workflow = require('../web/fuzzer-workflow.js');
const plain = value => JSON.parse(JSON.stringify(value));
const deferred = () => { let resolve; const promise = new Promise(yes => { resolve = yes; }); return { promise, resolve }; };
const tick = () => new Promise(resolve => setImmediate(resolve));
const rawRequest = (port = ':8080', absolute = false) => `GET ${absolute ? `http://example.com${port}` : ''}/?q=§x§ HTTP/1.1\r\nHost: example.com${port}\r\n\r\n`;
const parserNames = ['parseFuzzerRequestTemplate', 'parseEditableRawRequest', 'splitRawHttpMessage',
  'editableRequestBodyLength', 'decodedBase64Length', 'parseReplayHttpVersionToken', 'normalizeReplayHttpVersion',
  'headerValue', 'headerNameEquals', 'normalizedHeaders', 'validateRawHttpBodyFraming', 'buildEditableRawRequest',
  'mergeHeaders', 'createDefaultEditableRequest', 'httpRequestAuthoritiesEquivalent', 'normalizeHttpRequestAuthority',
  'authorityToTargetState', 'stripIpv6Brackets', 'normalizePortValue', 'defaultHttpPortForScheme',
  'normalizeRepeaterTargetInput', 'normalizeFuzzerTargetOverride', 'normalizeFuzzerTargetAuthority',
  'fuzzerRequestAuthorityFromText', 'fuzzerAuthorityFromSavedValue', 'activeFuzzerTargetForRequest',
  'fuzzerTargetAuthorityFromRequestText', 'fuzzerTargetAuthorityFromEditableRequest', 'joinAuthority'];
const transportNames = ['fuzzerTransportState', 'renderFuzzerTransport', 'setFuzzerTransport', 'setFuzzerServer', 'clearFuzzerTarget',
  'validateManualRepeaterTargetInput', 'isLikelyIpv6Literal', 'explicitAuthorityPort', 'fuzzerRunControls', 'targetStatesEquivalent', 'bindFuzzerTarget',
  'fuzzerRequestTextForAction', 'fuzzerSetupNode', 'markFuzzerDraftChanged'];
function control() {
  const classes = new Set(), listeners = {};
  return { value: '', disabled: false, textContent: '', listeners, attributes: {},
    setAttribute(name, value) { this.attributes[name] = value; },
    addEventListener(type, callback) { listeners[type] = callback; },
    classList: { toggle(name, on) { if (on) classes.add(name); else classes.delete(name); }, contains: name => classes.has(name) } };
}
function fixture(extraNames = []) {
  const state = { activeSession: { id: 'session-a' }, fuzzerBaseRequest: null, fuzzerTarget: null,
    fuzzerTargetRequestText: null, fuzzerRequestText: rawRequest(), fuzzerPayloadsText: 'one',
    fuzzerDraftVersion: 0, fuzzerRunToken: 3, fuzzerRunning: false };
  const nodes = { fuzzerTransportSelect: control(), fuzzerTransportHelp: control(), fuzzerClearTargetButton: control(),
    fuzzerHostInput: control(), fuzzerPortInput: control() };
  const els = { fuzzerPayloadsEditor: { value: 'one' } };
  let saves = 0, renders = 0;
  const c = loadFunctions([...parserNames, ...transportNames, ...extraNames], {
    state, els, workspaceLoaded: true, URL, URLSearchParams, TextEncoder, atob, SniperFuzzerWorkflow: workflow,
    document: { getElementById: id => nodes[id] || null }, getCMView: () => null,
    currentSessionId: () => state.activeSession.id,
    scheduleWorkspaceStateSave() { saves++; }, renderFuzzer() { renders++; c.renderFuzzerTransport(); },
    clearFuzzerAttackRecord() { state.fuzzerAttackRecord = null; state.fuzzerAttackRecordId = null; },
    hideFuzzerDetailPanel() {}, scheduleFuzzerSetupRender() {},
    normalizeFuzzerAttackRecord: value => value, fuzzerWorkspaceAttackRecordId: value => value.attack_record_id || null,
  });
  return { c, state, nodes, els, get saves() { return saves; }, get renders() { return renders; },
    model: () => workflow.preflight(c.parseFuzzerRequestTemplate(state.fuzzerRequestText), ['one'],
      { target: c.activeFuzzerTargetForRequest(state.fuzzerRequestText), attackType: 'sniper', namesAServer: c.namesARequestHost }),
    override(target = { scheme: 'https', host: '127.0.0.1', port: '8443' }) {
      state.fuzzerTarget = target; state.fuzzerTargetRequestText = c.fuzzerTargetAuthorityFromRequestText(state.fuzzerRequestText);
      return target;
    } };
}

test('fresh origin-form defaults to HTTPS; selecting HTTP changes only the cloned base scheme', () => {
  const f = fixture(); f.c.renderFuzzerTransport();
  assert.equal(f.nodes.fuzzerTransportSelect.value, 'https'); assert.equal(f.nodes.fuzzerTransportSelect.disabled, false);
  const raw = f.state.fuzzerRequestText;
  assert.equal(f.c.setFuzzerTransport('http'), true);
  assert.equal(f.state.fuzzerBaseRequest.scheme, 'http'); assert.equal(f.state.fuzzerRequestText, raw);
  assert.equal(f.model().effectiveTarget, 'http://example.com:8080');
  assert.equal(f.state.fuzzerDraftVersion, 1); assert.equal(f.state.fuzzerRunToken, 3); assert.equal(f.saves, 1);
  assert.equal(f.c.setFuzzerTransport('http'), false); assert.equal(f.saves, 1);
});

test('imported HTTP origin-form is shown accurately and retains all other source fields', () => {
  const f = fixture(), base = { ...f.c.createDefaultEditableRequest(), scheme: 'http', host: 'example.com:8080', http_version: 'HTTP/1.1' };
  f.state.fuzzerBaseRequest = base; f.c.renderFuzzerTransport();
  assert.equal(f.nodes.fuzzerTransportSelect.value, 'http');
  f.c.setFuzzerTransport('https');
  assert.notEqual(f.state.fuzzerBaseRequest, base); assert.equal(base.scheme, 'http');
  assert.deepEqual(plain(f.state.fuzzerBaseRequest), { ...plain(base), scheme: 'https' });
});

for (const port of [':8080', ':443', ':80', '']) test(`origin-form ${port || 'absent'} port follows existing explicit/default semantics`, () => {
  const f = fixture(); f.state.fuzzerRequestText = rawRequest(port);
  f.c.setFuzzerTransport('http');
  assert.equal(f.state.fuzzerRequestText, rawRequest(port));
  assert.equal(f.model().effectiveTarget, `http://example.com${port || ':80'}`);
  f.c.setFuzzerTransport('https');
  assert.equal(f.model().effectiveTarget, `https://example.com${port || ':443'}`);
});

test('absolute-form without override shows its parsed scheme and a visible URL-edit route', () => {
  const f = fixture(); f.state.fuzzerRequestText = rawRequest(':8080', true); f.c.renderFuzzerTransport();
  assert.equal(f.nodes.fuzzerTransportSelect.value, 'http'); assert.equal(f.nodes.fuzzerTransportSelect.disabled, true);
  assert.match(f.nodes.fuzzerTransportHelp.textContent, /edit.*request URL/i);
  const before = JSON.stringify(f.state);
  assert.equal(f.c.setFuzzerTransport('https'), false); assert.equal(JSON.stringify(f.state), before); assert.equal(f.saves, 0);
});

for (const absolute of [false, true]) for (const port of ['8080', '443']) test(`active ${absolute ? 'absolute' : 'origin'} override preserves explicit port ${port} and request binding`, () => {
  const f = fixture(); f.state.fuzzerRequestText = rawRequest(':8080', absolute);
  const target = f.override({ scheme: 'https', host: '127.0.0.1', port });
  const binding = f.state.fuzzerTargetRequestText, raw = f.state.fuzzerRequestText, base = f.state.fuzzerBaseRequest;
  f.c.renderFuzzerTransport(); assert.equal(f.nodes.fuzzerTransportSelect.disabled, false);
  assert.equal(f.nodes.fuzzerTransportSelect.value, 'https');
  assert.equal(f.c.setFuzzerTransport('http'), true);
  assert.notEqual(f.state.fuzzerTarget, target); assert.equal(target.scheme, 'https');
  assert.deepEqual(plain(f.state.fuzzerTarget), { scheme: 'http', host: '127.0.0.1', port });
  assert.equal(f.state.fuzzerTargetRequestText, binding); assert.equal(f.state.fuzzerRequestText, raw);
  assert.equal(f.state.fuzzerBaseRequest, base); assert.equal(f.model().effectiveTarget, `http://127.0.0.1:${port}`);
});

test('materialized default override port is preserved; a scheme-only override keeps its absent port', () => {
  const f = fixture();
  f.override(f.c.normalizeFuzzerTargetOverride({ scheme: 'https', host: '127.0.0.1', port: '' }));
  assert.equal(f.state.fuzzerTarget.port, '443'); f.c.setFuzzerTransport('http');
  assert.equal(f.state.fuzzerTarget.port, '443'); assert.equal(f.model().effectiveTarget, 'http://127.0.0.1:443');
  f.state.fuzzerRequestText = rawRequest(''); f.override({ scheme: 'https', host: '', port: '' });
  f.c.setFuzzerTransport('http'); assert.equal(f.state.fuzzerTarget.port, '');
  assert.equal(f.model().effectiveTarget, 'http://example.com:80');
});

test('an override that was chosen beside another scheme or Host is used, and takes a new transport', () => {
  for (const beside of ['http://example.com:8080', 'https://other.example.com:8080']) {
    const f = fixture(); f.override();
    f.state.fuzzerTargetRequestText = beside;
    assert.equal(f.model().effectiveTarget, 'https://127.0.0.1:8443');
    f.c.setFuzzerTransport('http');
    assert.equal(f.model().effectiveTarget, 'http://127.0.0.1:8443');
  }
});

test('an override stays, and is shown with its ×, when another Host is typed', () => {
  const f = fixture(['updateFuzzerRequestText']);
  // The server of a captured request, which its Host names too.
  f.override({ scheme: 'https', host: 'example.com', port: '8080' }); f.c.renderFuzzerTransport();
  const hidden = () => f.nodes.fuzzerClearTargetButton.classList.contains('hidden');
  assert.equal(hidden(), true);
  f.c.updateFuzzerRequestText(f.state.fuzzerRequestText.replace('Host: example.com', 'Host: other.example.com'), { userEdit: true });
  f.c.renderFuzzerTransport();
  assert.equal(hidden(), false);
  assert.equal(f.model().effectiveTarget, 'https://example.com:8080');
  f.override(); f.c.setFuzzerTransport('http');
  assert.deepEqual(plain(f.state.fuzzerTarget), { scheme: 'http', host: '127.0.0.1', port: '8443' });
  assert.equal(f.state.fuzzerTargetRequestText, 'https://other.example.com:8080');
  assert.equal(f.model().effectiveTarget, 'http://127.0.0.1:8443');
});

test('marking the Host value keeps the connection target chosen in Replay', () => {
  const f = fixture(['updateFuzzerRequestText']); f.override();
  const chosen = plain(f.c.activeFuzzerTargetForRequest(f.state.fuzzerRequestText));
  assert.ok(chosen);
  const marked = f.state.fuzzerRequestText.replace(/Host: ([^\r\n]+)/, 'Host: §$1§');
  assert.deepEqual(plain(f.c.activeFuzzerTargetForRequest(marked)), chosen);
  // What a run saves beside the target is the host itself, marks or not.
  assert.equal(f.c.fuzzerTargetAuthorityFromRequestText(marked), f.c.fuzzerTargetAuthorityFromRequestText(f.state.fuzzerRequestText));
  // Another Host is asked of the same server.
  const other = marked.replace('example.com', 'other.example.com');
  assert.deepEqual(plain(f.c.activeFuzzerTargetForRequest(other)), chosen);
  f.c.updateFuzzerRequestText(other, { userEdit: true });
  assert.deepEqual(plain(f.c.activeFuzzerTargetForRequest(other)), chosen);
});

for (const condition of ['loading', 'empty', 'invalid', 'oversized', 'invalid-choice']) test(`${condition} guards both displayed transport and direct handler`, () => {
  const f = fixture();
  if (condition === 'loading') f.c.workspaceLoaded = false;
  if (condition === 'empty') f.state.fuzzerRequestText = '';
  if (condition === 'invalid') f.state.fuzzerRequestText = 'not a raw HTTP request';
  if (condition === 'oversized') f.state.fuzzerRequestText += 'a'.repeat(2 * 1024 * 1024);
  const before = JSON.stringify(f.state); f.c.renderFuzzerTransport();
  if (condition !== 'invalid-choice') assert.equal(f.nodes.fuzzerTransportSelect.disabled, true);
  assert.equal(f.c.setFuzzerTransport(condition === 'invalid-choice' ? 'ftp' : 'http'), false);
  assert.equal(JSON.stringify(f.state), before); assert.equal(f.saves, 0);
});

for (const override of [false, true]) test(`existing workspace round-trip restores ${override ? 'override' : 'base'} transport`, () => {
  const f = fixture(['snapshotFuzzerWorkspace', 'readFuzzerWorkspace', 'cloneEditableRequest']);
  if (override) f.override(); f.c.setFuzzerTransport('http');
  const snapshot = plain(f.c.snapshotFuzzerWorkspace(f.state));
  Object.assign(f.state, { fuzzerBaseRequest: null, fuzzerTarget: null, fuzzerTargetRequestText: null });
  Object.assign(f.state, f.c.readFuzzerWorkspace(snapshot)); f.c.renderFuzzerTransport();
  assert.equal(f.nodes.fuzzerTransportSelect.value, 'http');
  assert.deepEqual(plain(f.c.snapshotFuzzerWorkspace(f.state)), snapshot);
});

for (const payloads of ['', 'a'.repeat(65537)]) test(`actual setup render keeps valid request transport editable with ${payloads ? 'invalid' : 'missing'} payloads and no markers`, () => {
  const f = fixture(['renderFuzzerSetup', 'renderFuzzerPayloadImportStatus', 'fuzzerSetupPreflight','fuzzerRunControls',
    'fuzzerPayloadCount', 'splitFuzzerPayloadLines', 'replayHttpVersionFromText', 'escapeHtml']);
  for (const id of ['fuzzerPreflightSummary', 'fuzzerPreflightNotice', 'fuzzerHostInput', 'fuzzerPortInput', 'startFuzzerButton']) f.nodes[id] = control();
  f.c.renderFuzzerMarkerControl = () => {};
  f.state.fuzzerRequestText = rawRequest().replace('§x§', 'x'); f.state.fuzzerPayloadsText = payloads;
  f.c.renderFuzzerSetup();
  assert.equal(f.nodes.startFuzzerButton.disabled, true);
  assert.equal(f.nodes.fuzzerTransportSelect.disabled, false);
  assert.equal(f.c.setFuzzerTransport('http'), true); f.c.renderFuzzerSetup();
  assert.equal(f.nodes.fuzzerTransportSelect.value, 'http');
  assert.deepEqual([f.nodes.fuzzerHostInput.value, f.nodes.fuzzerPortInput.value], ['example.com', '8080']);
});

test('handler rechecks a request changed to absolute-form since its last render', () => {
  const f = fixture(); f.c.renderFuzzerTransport(); assert.equal(f.nodes.fuzzerTransportSelect.disabled, false);
  f.state.fuzzerRequestText = rawRequest(':8080', true);
  assert.equal(f.c.setFuzzerTransport('https'), false);
  assert.equal(f.nodes.fuzzerTransportSelect.disabled, true); assert.equal(f.nodes.fuzzerTransportSelect.value, 'http');
  assert.equal(f.state.fuzzerBaseRequest, null); assert.equal(f.saves, 0);
});

for (const phase of ['pending-start', 'running', 'restored-running']) test(`${phase} transport edits apply to next draft without abandoning active ownership`, () => {
  const f = fixture(); f.state.fuzzerRunning = phase !== 'restored-running';
  if (phase !== 'pending-start') {
    f.state.fuzzerRunningAttackId = 'active-run'; f.state.fuzzerAttackRecord = { id: 'active-run', running: true };
    f.state.fuzzerAttackRecordId = 'active-run';
  }
  if (phase === 'restored-running') f.state.fuzzerRestoredRun = { id: 'active-run' };
  const token = f.state.fuzzerRunToken, running = f.state.fuzzerRunning, restored = f.state.fuzzerRestoredRun;
  f.c.renderFuzzerTransport(); assert.equal(f.nodes.fuzzerTransportSelect.disabled, false);
  f.c.setFuzzerTransport('http');
  assert.equal(f.state.fuzzerRunToken, token); assert.equal(f.state.fuzzerRunning, running);
  assert.equal(f.state.fuzzerRestoredRun, restored);
  if (phase !== 'pending-start') {
    assert.equal(f.state.fuzzerRunningAttackId, 'active-run'); assert.equal(f.state.fuzzerAttackRecord, null);
    assert.match(f.state.fuzzerNotice, /next run/);
  }
});

function startFixture() {
  const f = fixture(['runFuzzerAttack', 'fuzzerRunControls', 'isCurrentFuzzerRun', 'splitFuzzerPayloadLines', 'fuzzerPayloadCount',
    'fuzzerPayloadTextWithinLimits', 'replayHttpVersionFromText']);
  const flushed = deferred(), replied = deferred(), followed = deferred(), requests = [];
  Object.assign(f.c, { expectedActiveSessionIdForWrite: value => value,
    flushWorkspaceStateForReplayAction: () => flushed.promise,
    fetch: async (url, options) => { requests.push({ url, body: JSON.parse(options.body) }); return replied.promise; },
    setFuzzerAttackRecord(record) { f.state.fuzzerAttackRecord = record; f.state.fuzzerAttackRecordId = record?.id || null; },
    followFuzzerAttack: () => followed.promise, scheduleRefresh() {}, showToast() {},
    WorkspaceStateConflictError: class WorkspaceStateConflictError extends Error {}, console: { error() {} },
  });
  return Object.assign(f, { flushed, replied, followed, requests });
}

test('transport edit during pending workspace flush prevents the stale run POST', async () => {
  const f = startFixture(), job = f.c.runFuzzerAttack();
  f.c.setFuzzerTransport('http'); f.flushed.resolve(7); await job;
  assert.equal(f.requests.length, 0); assert.equal(f.state.fuzzerBaseRequest.scheme, 'http');
});

for (const editWhen of ['before response', 'while running']) for (const override of [false, true]) test(`${editWhen} ${override ? 'override' : 'base'} transport edit survives accepted run completion`, async () => {
  const f = startFixture(); if (override) f.override();
  const job = f.c.runFuzzerAttack(); f.flushed.resolve(7);
  await tick();
  assert.equal(f.requests[0].body.template.scheme, 'https');
  if (editWhen === 'before response') f.c.setFuzzerTransport('http');
  f.replied.resolve({ ok: true, json: async () => ({ id: 'run-a', running: true, results: [] }) });
  await tick();
  assert.equal(f.state.fuzzerRunningAttackId, 'run-a');
  if (editWhen === 'while running') f.c.setFuzzerTransport('http');
  assert.equal(f.state.fuzzerRunningAttackId, 'run-a');
  f.followed.resolve({ id: 'run-a', running: false, results: [] }); await job;
  assert.equal(override ? f.state.fuzzerTarget.scheme : f.state.fuzzerBaseRequest.scheme, 'http');
  assert.equal(f.state.fuzzerRequestText, rawRequest()); assert.equal(f.state.fuzzerRunningAttackId, null);
});

test('restored-run transport edit retains the real poll and Stop ownership until terminal status', async () => {
  const f = fixture(['followRestoredFuzzerAttack', 'followFuzzerAttack', 'stopFuzzerAttack', 'sessionQueryPath']);
  const timers = [], requests = [];
  Object.assign(f.c, { FUZZER_POLL_MS: 0, setTimeout: callback => timers.push(callback),
    requireOkResponse: async response => assert.equal(response.ok, true),
    fetch: (url, options) => { const pending = deferred(); requests.push({ url, options, ...pending }); return pending.promise; },
  });
  f.state.fuzzerAttackRecord = { id: 'restored-run', running: true, results: [] }; f.state.fuzzerAttackRecordId = 'restored-run';
  const follow = f.c.followRestoredFuzzerAttack(f.state.fuzzerAttackRecord, 'session-a', () => f.state.fuzzerAttackRecordId === 'restored-run');
  const token = f.state.fuzzerRunToken; f.c.setFuzzerTransport('http');
  assert.equal(f.state.fuzzerRunToken, token); assert.equal(f.state.fuzzerRunningAttackId, 'restored-run');
  timers.shift()(); await tick();
  const poll = requests.shift(); assert.match(poll.url, /\/restored-run\?odd=true&after=0&session_id=session-a$/);
  const stop = f.c.stopFuzzerAttack(), stopRequest = requests.shift();
  assert.match(stopRequest.url, /\/restored-run\/stop$/); assert.equal(stopRequest.options.method, 'POST');
  stopRequest.resolve({ ok: true, status: 200 }); await stop;
  assert.equal(f.state.fuzzerRunningAttackId, 'restored-run');
  poll.resolve({ ok: true, status: 200, json: async () => ({ id: 'restored-run', running: false, stopped: true, results: [] }) });
  await follow;
  assert.equal(f.state.fuzzerRunningAttackId, null); assert.equal(f.state.fuzzerRestoredRun, null);
  assert.equal(f.state.fuzzerBaseRequest.scheme, 'http'); assert.equal(f.state.fuzzerAttackRecord, null);
});

test('native selector change is wired to transport edit and guarded after loading changes', () => {
  const f = fixture(['initFuzzerSetupControls']);
  for (const name of ['markFuzzerEditorSelection', 'removeFuzzerEditorPosition', 'renderFuzzerMarkerControl',
    'clearFuzzerMarkers']) f.c[name] = () => {};
  f.c.initFuzzerSetupControls();
  const select = f.nodes.fuzzerTransportSelect;
  select.value = 'http'; select.listeners.change({ target: select });
  assert.equal(f.state.fuzzerBaseRequest.scheme, 'http');
  f.c.workspaceLoaded = false; select.value = 'https'; select.listeners.change({ target: select });
  assert.equal(f.state.fuzzerBaseRequest.scheme, 'http');
});

test('initialized empty draft does not repeat the editor prompt in transport help', () => {
  const f = fixture();
  f.state.fuzzerRequestText = '';
  f.c.renderFuzzerTransport();
  assert.equal(f.nodes.fuzzerTransportSelect.disabled, true);
  assert.equal(f.nodes.fuzzerTransportHelp.textContent, '');
  assert.equal(f.nodes.fuzzerTransportHelp.classList.contains('hidden'), true);
  f.state.fuzzerRequestText = 'not a request';
  f.c.renderFuzzerTransport();
  assert.equal(f.nodes.fuzzerTransportHelp.textContent, 'Fix the request to choose transport.');
  assert.equal(f.nodes.fuzzerTransportHelp.classList.contains('hidden'), false);
});

test('a target of its own can be taken off, so that the request goes to its host', () => {
  const f = fixture(); f.c.renderFuzzerTransport();
  const hidden = () => f.nodes.fuzzerClearTargetButton.classList.contains('hidden');
  assert.equal(hidden(), true);
  f.override(); f.c.renderFuzzerTransport();
  assert.equal(hidden(), false);
  f.c.clearFuzzerTarget();
  assert.equal(hidden(), true);
  assert.equal(f.model().effectiveTarget, 'https://example.com:8080');
  assert.equal(f.state.fuzzerDraftVersion, 1); assert.equal(f.saves, 1);
});

test('the URL in the request line decides the transport only where the request goes to it', () => {
  const f = fixture();
  const line = (scheme, host) => { f.state.fuzzerRequestText = `GET ${scheme}://internal.example.com/a?x=§1§ HTTP/1.1\n${host}\n\n`; };
  for (const scheme of ['http', 'https']) {
    line(scheme, 'Host: shop.example.com');
    f.c.renderFuzzerTransport();
    assert.equal(f.nodes.fuzzerTransportSelect.disabled, false, scheme);
    assert.equal(f.nodes.fuzzerTransportHelp.textContent, '', scheme);
    for (const host of ['Host: internal.example.com', 'X-A: 1']) {
      line(scheme, host);
      f.c.renderFuzzerTransport();
      assert.equal(f.nodes.fuzzerTransportSelect.disabled, true, `${scheme} ${host}`);
      assert.equal(f.nodes.fuzzerTransportSelect.value, scheme);
    }
  }
  line('https', 'Host: shop.example.com');
  assert.equal(f.c.setFuzzerTransport('http'), true);
  assert.equal(f.c.parseFuzzerRequestTemplate(f.state.fuzzerRequestText).scheme, 'http');
});

test('the server of a draft is changed beside its transport, as in Replay, and Host stays as it is', () => {
  const f = fixture(), { fuzzerHostInput: host, fuzzerPortInput: port } = f.nodes, request = f.state.fuzzerRequestText;
  f.c.renderFuzzerTransport();
  assert.deepEqual([host.value, port.value, host.disabled], ['example.com', '8080', false]);
  f.c.document.activeElement = host;
  host.value = '127.0.0.1'; f.c.setFuzzerServer();
  assert.equal(f.model().effectiveTarget, 'https://127.0.0.1:8080');
  f.c.document.activeElement = port;
  port.value = '8443'; f.c.setFuzzerServer();
  assert.equal(f.model().effectiveTarget, 'https://127.0.0.1:8443');
  assert.equal(f.nodes.fuzzerClearTargetButton.classList.contains('hidden'), false);
  assert.equal(f.state.fuzzerRequestText, request);
  assert.equal(f.saves, 2);
  // What is empty is the Host's again, and says so once it is left.
  f.c.document.activeElement = host;
  host.value = ''; f.c.setFuzzerServer();
  assert.equal(f.model().effectiveTarget, 'https://example.com:8443');
  assert.deepEqual([host.value, host.placeholder, port.value], ['', 'example.com:8080', '8443']);
  f.c.document.activeElement = null; f.c.renderFuzzerTransport();
  assert.equal(host.value, 'example.com');
});

test('a port that is emptied is that of the Host, or the usual one where the Host has none', () => {
  const f = fixture(), { fuzzerHostInput: host, fuzzerPortInput: port } = f.nodes;
  const empty = server => { host.value = server; port.value = ''; f.c.setFuzzerServer(); return f.model().effectiveTarget; };
  assert.equal(empty('example.com'), 'https://example.com:8080');
  assert.equal(empty('127.0.0.1'), 'https://127.0.0.1:8080');
  f.state.fuzzerRequestText = f.state.fuzzerRequestText.replace('example.com:8080', 'example.com');
  assert.equal(empty('127.0.0.1'), 'https://127.0.0.1:443');
});

test('a server that is emptied and typed anew keeps the port and transport of the draft', () => {
  const f = fixture(), { fuzzerHostInput: host, fuzzerPortInput: port } = f.nodes;
  f.state.fuzzerRequestText = rawRequest(''); f.override({ scheme: 'http', host: '127.0.0.1', port: '8080' });
  f.c.renderFuzzerTransport(); f.c.document.activeElement = host;
  for (const typed of ['', '1', '127.0.0.2']) { host.value = typed; f.c.setFuzzerServer(); }
  assert.equal(f.model().effectiveTarget, 'http://127.0.0.2:8080');
  assert.deepEqual([f.nodes.fuzzerTransportSelect.value, port.value], ['http', '8080']);
});

test('a request without a Host goes to the server that is given, and is refused without one', () => {
  for (const line of ['', 'Host:\r\n', 'Host: a b\r\n']) {
    const f = fixture(['updateFuzzerRequestText']), { fuzzerHostInput: host, fuzzerPortInput: port, fuzzerTransportSelect: transport } = f.nodes;
    f.state.fuzzerRequestText = `GET /?q=§x§ HTTP/1.1\r\n${line}\r\n`;
    f.c.renderFuzzerTransport(f.state.fuzzerRequestText, null);
    assert.deepEqual([host.disabled, port.disabled, transport.disabled, f.nodes.fuzzerTransportHelp.textContent], [false, false, false, ''], line);
    if (!line.includes('a b')) assert.throws(() => f.model(), /missing a Host header/);
    // In any order, each when it is left.
    port.value = '8080'; f.c.setFuzzerServer();
    assert.equal(port.value, '8080');
    host.value = '127.0.0.1'; f.c.setFuzzerServer(); f.c.setFuzzerTransport('http');
    const model = f.model(), [{ request }] = model.samples;
    assert.deepEqual([model.valid, model.effectiveTarget, request.host], [true, 'http://127.0.0.1:8080', '127.0.0.1:8080'], line);
    assert.deepEqual(plain(request.headers.map(header => header.value)), line ? [line.slice(5).trim()] : []);
    assert.equal(f.nodes.fuzzerClearTargetButton.classList.contains('hidden'), false);
    // The port that is emptied is the usual one: no Host says another.
    port.value = ''; f.c.setFuzzerServer();
    assert.equal(f.model().effectiveTarget, 'http://127.0.0.1:80');
    // A Host that is typed then is what is sent, and moves nothing.
    const without = f.state.fuzzerRequestText;
    f.c.updateFuzzerRequestText(without.replace(`1.1\r\n${line}`, '1.1\r\nHost: example.com\r\n'), { userEdit: true });
    assert.equal(f.model().effectiveTarget, 'http://127.0.0.1:80');
    f.c.updateFuzzerRequestText(without, { userEdit: true });
    f.c.clearFuzzerTarget();
    if (!line.includes('a b')) assert.throws(() => f.model(), /missing a Host header/);
  }
});

test('a port that is typed where the payloads name the server goes with each of them', () => {
  const f = fixture(), { fuzzerHostInput: host, fuzzerPortInput: port } = f.nodes;
  const type = (field, ...values) => { f.c.document.activeElement = field; for (const value of values) { field.value = value; f.c.setFuzzerServer(); } };
  const goes = () => { const { samples: [sample], errors } = f.model(); return sample?.effectiveTarget || errors; };
  f.state.fuzzerRequestText = rawRequest('').replace('§x§', 'x').replace('Host: example', 'Host: §example§');
  f.c.renderFuzzerTransport();
  type(port, '8443');
  assert.equal(goes(), 'https://one.com:8443');
  f.c.document.activeElement = null; f.c.renderFuzzerTransport();
  assert.deepEqual([host.value, port.value, f.nodes.fuzzerClearTargetButton.classList.contains('hidden')], ['', '8443', false]);
  // Neither field takes the transport along when it is emptied.
  f.c.setFuzzerTransport('http'); type(port, '', '8080');
  assert.equal(goes(), 'http://one.com:8080');
  type(host, '127.0.0.1');
  assert.equal(goes(), 'http://127.0.0.1:8080');
  type(host, '', '127.0.0.2');
  assert.equal(goes(), 'http://127.0.0.2:8080');
  // Without the marks, the empty field is that of the Host's name.
  type(host, ''); f.c.document.activeElement = null;
  f.state.fuzzerRequestText = rawRequest(''); f.c.renderFuzzerTransport();
  assert.deepEqual([host.value, port.value, f.model().effectiveTarget], ['example.com', '8080', 'http://example.com:8080']);
  f.c.clearFuzzerTarget();
  assert.equal(f.state.fuzzerTarget, null);
});

test('a server that cannot be one keeps the attack back, and stays as it was typed', () => {
  const f = fixture(), { fuzzerHostInput: host, fuzzerPortInput: port } = f.nodes;
  f.c.renderFuzzerTransport();
  host.value = 'api.example.com/v1'; f.c.setFuzzerServer();
  assert.match(f.c.fuzzerRunControls().error, /must not include path/);
  assert.deepEqual([host.value, host.attributes['aria-invalid'], port.attributes['aria-invalid']], ['api.example.com/v1', 'true', 'false']);
  assert.equal(f.saves, 0);
  host.value = 'api.example.com'; f.c.setFuzzerServer();
  assert.equal(f.c.fuzzerRunControls().error, undefined);
  assert.equal(f.model().effectiveTarget, 'https://api.example.com:8080');
  // Another draft does not get what was typed for this one.
  port.value = '99999'; f.c.setFuzzerServer();
  assert.ok(f.c.fuzzerRunControls().error);
  f.state.fuzzerDraftVersion += 1; f.c.renderFuzzerTransport();
  assert.deepEqual([port.value, f.c.fuzzerRunControls().error], ['8080', undefined]);
});

test('no server is shown where the payloads name it', () => {
  const f = fixture(), { fuzzerHostInput: host } = f.nodes;
  // By a payload that is the name of a header, as the preview finds.
  f.c.renderFuzzerTransport(undefined, undefined, true);
  assert.equal(host.value, '');
  f.state.fuzzerRequestText = f.state.fuzzerRequestText.replace('Host: example.com', 'Host: §example§.com');
  f.c.renderFuzzerTransport();
  assert.deepEqual([host.value, host.placeholder], ['', '§example§.com:8080']);
  host.value = 'example.com'; f.c.setFuzzerServer();
  assert.equal(f.model().effectiveTarget, 'https://example.com:443');
});

// Reset beside what opens a draft: a captured request, or a paste into none.
function resetFixture() {
  const f = fixture(['resetFuzzer', 'invalidateFuzzerRun', 'updateFuzzerRequestText', 'openFuzzerFromRecord', 'keepFuzzerBase', 'bodyCharset',
    'applyFuzzerWorkspace', 'readFuzzerWorkspace', 'snapshotFuzzerWorkspace', 'cloneEditableRequest', 'workspaceSnapshotValueChanged']);
  Object.assign(f.c, { openedCharsets: new WeakMap(), isRequestPreviewTruncated: () => false, setActiveTool() {}, renderToolPanels() { f.c.renderFuzzerTransport(); },
    editableRequestFromRecord: record => ({ ...f.c.createDefaultEditableRequest(), ...record.request }), setFuzzerAttackRecord() {}, hydrateFuzzerAttackRecordById() {} });
  const type = (host, port) => { Object.assign(f.nodes.fuzzerHostInput, { value: host }); if (port) f.nodes.fuzzerPortInput.value = port; f.c.setFuzzerServer(); };
  const paste = text => { f.c.updateFuzzerRequestText(text, { userEdit: true }); f.c.renderFuzzerTransport(); };
  const shown = () => [f.nodes.fuzzerTransportSelect.value, f.nodes.fuzzerHostInput.value, f.nodes.fuzzerPortInput.value];
  return Object.assign(f, { type, paste, shown });
}
const captured = (host, over = {}) => ({ id: 'row', kind: 'http', request: { method: 'GET', scheme: 'http', path: '/a', body: '',
  host, headers: [{ name: 'Host', value: host }], ...over } });

test('Reset lets go of the server of a pasted request, so that the next one goes to its own Host', () => {
  const f = resetFixture();
  f.state.fuzzerRequestText = ''; f.paste(rawRequest(''));
  f.type('127.0.0.1');
  assert.equal(f.model().effectiveTarget, 'https://127.0.0.1:443');
  f.c.resetFuzzer();
  f.paste(rawRequest('').replace('example.com', 'other.example.com'));
  assert.equal(f.model().effectiveTarget, 'https://other.example.com:443');
  assert.deepEqual(f.shown(), ['https', 'other.example.com', '443']);
});

test('Reset puts back the server and transport that a captured request came with', () => {
  for (const [request, server] of [
    [captured('example.com:8080'), ['http', 'example.com', '8080']],
    // Read through a tunnel to an address, under a name of another server.
    [captured('192.0.2.10:8443', { scheme: 'https', headers: [{ name: 'Host', value: 'shop.example.com' }] }), ['https', '192.0.2.10', '8443']],
    // From a file: HTTP/2 without a Host header, so the text has the one of the base.
    [captured('example.com:8080', { http_version: 'HTTP/2.0', headers: [] }), ['http', 'example.com', '8080']],
  ]) {
    const f = resetFixture(); f.state.fuzzerPayloadsText = ''; f.c.openFuzzerFromRecord(request);
    const text = f.state.fuzzerRequestText, opened = plain(f.c.snapshotFuzzerWorkspace(f.state));
    assert.deepEqual(f.shown(), server);
    f.c.setFuzzerTransport(server[0] === 'http' ? 'https' : 'http'); f.c.resetFuzzer();
    assert.deepEqual(f.shown(), server);
    f.type('127.0.0.1', '9443'); f.paste(text.replace(/Host: .*/i, 'Host: other.example.com')); f.c.resetFuzzer();
    assert.equal(f.state.fuzzerRequestText, text);
    assert.deepEqual(f.shown(), server);
    assert.deepEqual(plain(f.c.snapshotFuzzerWorkspace(f.state)), opened);
    // A server that was refused goes too, with no other change.
    f.type('127.0.0.1/v1'); assert.ok(f.c.fuzzerRunControls().error);
    f.c.resetFuzzer();
    assert.deepEqual([f.c.fuzzerRunControls().error, ...f.shown()], [undefined, ...server]);
  }
});

test('Reset puts back the server that a saved draft came with', () => {
  const f = resetFixture(); f.c.openFuzzerFromRecord(captured('example.com:8080')); f.type('127.0.0.1');
  const saved = plain(f.c.snapshotFuzzerWorkspace(f.state));
  const g = resetFixture(); g.c.applyFuzzerWorkspace(g.c.readFuzzerWorkspace(saved), 'session-a'); g.c.renderFuzzerTransport();
  g.type('127.0.0.2'); g.c.resetFuzzer();
  assert.deepEqual(g.shown(), ['http', '127.0.0.1', '8080']);
});

test('what was refused as the server of one draft is not said of another that is loaded or replaces it', () => {
  const load = (f, saved, options) => {
    f.c.applyFuzzerWorkspace(f.c.readFuzzerWorkspace(saved), 'session-a', options); f.c.renderFuzzerTransport();
  };
  for (const replaced of [false, true]) {
    const f = resetFixture(); f.c.openFuzzerFromRecord(captured('example.com:8080')); f.type('127.0.0.1');
    const saved = plain(f.c.snapshotFuzzerWorkspace(f.state));
    f.type('127.0.0.1/v1'); assert.ok(f.c.fuzzerRunControls().error);
    // A run of sniper-cli is no other draft: what is typed stays.
    load(f, { ...saved, attack_record_id: 'run' }, { keepShownRun: true });
    assert.equal(f.nodes.fuzzerHostInput.value, '127.0.0.1/v1');
    if (replaced) load(f, { ...saved, target: { ...saved.target, host: '127.0.0.3' } }, { keepShownRun: true });
    else {
      // Another session is shown and left again. Its draft is empty.
      load(f, {}); f.nodes.fuzzerHostInput.value = ''; load(f, saved);
    }
    assert.equal(f.c.fuzzerRunControls().error, undefined);
    assert.deepEqual(f.shown(), ['http', replaced ? '127.0.0.3' : '127.0.0.1', '8080']);
  }
});
