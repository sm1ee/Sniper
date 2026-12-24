// Inert saved history and shipped editor state only; no app, server or request execution.
const assert = require('node:assert/strict');
const vm = require('node:vm');
const test = require('node:test');
const fs = require('node:fs');
const { appSource } = require('./frontend-test-helpers.cjs');
const { editorFixture, source } = require('./replay-editor-fixture.cjs');
const swipeSource = process.env.REPLAY_SWIPE_SOURCE ? fs.readFileSync(process.env.REPLAY_SWIPE_SOURCE, 'utf8') : appSource;

function setup() {
  const f = editorFixture();
  for (const tab of [f.a, f.b]) {
    tab.historyEntries = [0, 1].map(index => ({
      request: { ...tab.baseRequest, path: `/${tab.customLabel}-history-${index}` },
      requestText: `GET /${tab.customLabel}-history-${index} HTTP/1.1\r\nHost: example.com\r\n\r\n`,
    }));
    tab.historyIndex = 1;
  }
  const timers = new Map(); let next = 0;
  Object.assign(f.context, {
    setTimeout: callback => { timers.set(++next, callback); return next; },
    clearTimeout: id => timers.delete(id),
  });
  f.context.window.matchMedia = () => ({ matches: true });
  f.context.REPEATER_HISTORY_LIMIT = 30;
  for (const name of ['normalizeHttpRequestAuthority', 'httpRequestAuthoritiesEquivalent', 'joinAuthority', 'targetStatesEquivalent', 'deriveRepeaterRequest', 'parseEditableRawRequest', 'canNavigateReplayHistory', 'isUnsentReplayEntry', 'recordRepeaterHistory', 'cloneRepeaterHistoryEntry', 'replayEntryTarget', 'keepUnsentReplayEdit', 'restoreRepeaterHistoryEntry', 'navigateReplayHistory']) {
    vm.runInContext(source(name), f.context);
  }
  vm.runInContext(swipeSource.slice(swipeSource.indexOf('const REPLAY_SWIPE_THRESHOLD_PX'), swipeSource.indexOf('function navigateReplayHistory')), f.context);
  f.render();
  f.timers = timers;
  f.pull = (deltaX = -180) => f.context.onReplaySwipeWheel({ deltaX, deltaY: 0, preventDefault() {} }, {});
  f.settle = () => f.context.settleReplaySwipe();
  return f;
}

test('healthy backward/forward gesture commits once, including harmless redraw/selection', () => {
  const f = setup(); f.pull(); f.render();
  f.cv().view.dispatch({ selection: { anchor: 1 } });
  f.settle(); f.settle();
  assert.equal(f.a.historyIndex, 0);
  f.pull(180); f.settle(); assert.equal(f.a.historyIndex, 1);
  assert.equal(f.requests.length, 0);
});

test('swipe begun on A cannot overwrite unsent request on B', () => {
  const f = setup(); const beforeA = f.a.requestText; const beforeB = f.b.requestText;
  f.pull(); f.switchTo(f.b); f.settle();
  assert.equal(f.b.requestText, beforeB); assert.equal(f.a.requestText, beforeA);
  assert.equal(f.a.historyIndex, 1); assert.equal(f.b.historyIndex, 1);
});

for (const [name, interrupt] of [
  ['tab away and back', f => { f.switchTo(f.b); f.switchTo(f.a); }],
  ['session changed', f => { f.state.activeSession = { id: 'session-b' }; }],
  ['workspace reloaded', f => { f.context.workspaceStateGeneration++; }],
  ['workspace unloaded', f => { f.context.workspaceLoaded = false; }],
  ['tool changed', f => { f.state.activeTool = 'proxy'; }],
  ['tab replaced with same id', f => { f.state.replayTabs[0] = { ...f.a }; }],
  ['new request edit', f => f.edit(5, 6, 'new')],
  ['request edit then undo', f => { f.edit(5, 6, 'new'); f.undo(); }],
  ['new target draft', f => { f.els.replayHostInput.value = 'draft.example.com'; }],
  ['new version draft', f => { f.versionSelect.value = 'HTTP/2'; }],
  ['explicit cancellation', f => f.context.resetReplaySwipe()],
  ['sending began', f => f.context._replaySendControllers.set(f.a.id, {})],
]) {
  test(`pending gesture does not navigate after ${name}`, () => {
    const f = setup(); f.pull(); interrupt(f); const before = f.a.requestText;
    f.settle(); assert.equal(f.a.historyIndex, 1); assert.equal(f.a.requestText, before);
    for (const tab of f.state.replayTabs) assert.equal(tab.historyIndex, 1);
    assert.equal(f.requests.length, 0);
  });
}

test('remaining wheel events cannot re-arm the same stale gesture on another tab', () => {
  const f = setup(); f.pull(); f.switchTo(f.b); f.pull(); f.pull(); f.settle();
  assert.equal(f.b.historyIndex, 1);
  f.pull(); f.settle(); assert.equal(f.b.historyIndex, 0);
});

test('native release and mouseleave cancellation preserve existing behavior', () => {
  const f = setup(); f.context.window.__sniperScrollGesture('began'); f.pull();
  f.context.window.__sniperScrollGesture('ended'); assert.equal(f.a.historyIndex, 0);
  const listeners = {};
  const workbench = { addEventListener: (name, listener) => { listeners[name] = listener; } };
  const getElement = f.document.getElementById;
  f.document.getElementById = id => id === 'httpReplayWorkbench' ? workbench : getElement(id);
  f.context.wireReplayHistorySwipe();
  f.context.window.__sniperScrollGesture('began'); f.pull(180); listeners.mouseleave();
  f.context.window.__sniperScrollGesture('ended'); assert.equal(f.a.historyIndex, 0);
});


test('quiet-wheel timer settles while a short or retreated pull never commits', () => {
  const f = setup(); f.pull(-80); f.settle(); assert.equal(f.a.historyIndex, 1);
  f.pull(); f.pull(100); f.settle(); assert.equal(f.a.historyIndex, 1);
  f.pull(); [...f.timers.values()][0](); assert.equal(f.a.historyIndex, 0);
});

test('in-place hex byte edits invalidate the release without copying on each wheel', () => {
  const f = setup(); f.state.replayMessageViews.request = 'hex'; f.render();
  let snapshots = 0;
  const snapshot = f.context.replaySwipeDraftSnapshot;
  f.context.replaySwipeDraftSnapshot = tab => { snapshots++; return snapshot(tab); };
  f.pull(); f.pull(-10); f.pull(-10); assert.equal(snapshots, 1);
  f.a.requestBytes[5] ^= 1;
  f.settle(); assert.equal(snapshots, 2); assert.equal(f.a.historyIndex, 1);
});

test('legacy uncommitted hex input remains untouched when edited during a pull', () => {
  const f = setup(); f.state.replayMessageViews.request = 'hex';
  f.context.getCMView = () => null; f.els.replayRequestCM = null;
  f.a.requestBytes = new Uint8Array([65]);
  const input = { value: '41' };
  f.els.replayRequestHighlight = { innerText: '', querySelector: () => input };
  f.pull(); input.value = 'f'; f.settle();
  assert.equal(f.a.historyIndex, 1); assert.equal(input.value, 'f');
  assert.equal(f.a.requestBytes[0], 65);
});

test('an edit that was not sent stays as the newest entry when < or > leaves it', () => {
  const f = setup(), steps = f.a.historyEntries, texts = () => f.a.historyEntries.map(entry => entry.requestText);
  const go = direction => f.context.navigateReplayHistory(direction);
  steps.forEach(entry => { entry.notice = 'The server refused.'; });
  const sent = texts();
  f.a.requestText = sent[1];
  go(-1); go(1); go(-1); go(1);
  assert.deepEqual(texts(), sent, 'nothing was edited');

  const draft = sent[1].replace('history-1', 'draft');
  f.a.requestText = draft;
  go(-1);
  assert.equal(f.a.requestText, sent[0]);
  assert.deepEqual(texts(), [...sent, draft]);
  go(1); go(1);
  assert.equal(f.a.requestText, draft);
  assert.equal(f.a.notice, '');
  // More of the same edit is not one more entry.
  f.a.requestText = `${draft}more`;
  go(-1);
  assert.deepEqual(texts(), [...sent, `${draft}more`]);

  // Another server is an edit too.
  go(-1); f.a.targetHost = 'other.example.com'; f.a.targetManuallyEdited = true;
  go(1);
  assert.deepEqual(f.a.historyEntries.map(entry => entry.targetHost || ''), ['', '', 'example.com', 'other.example.com']);
  assert.equal(f.a.historyIndex, 1);
});

test('an entry that was sent stays, also without an answer or a reason', () => {
  // 0.5.0 saved one so when its answer was too large.
  const f = setup(), texts = () => f.a.historyEntries.map(entry => entry.requestText), sent = texts();
  const draft = sent[0].replace('history-0', 'draft');
  for (const [at, direction] of [[0, 1], [1, -1]]) {
    f.a.historyIndex = at; f.a.requestText = draft;
    f.context.navigateReplayHistory(direction);
    assert.deepEqual(texts(), [...sent, draft]);
    f.a.historyEntries.pop();
  }
  // It is there too when the edit goes out.
  f.a.historyIndex = 0;
  f.context.recordRepeaterHistory(f.a, { request: f.a.baseRequest, requestText: draft, target: {} });
  assert.deepEqual(texts(), [...sent, draft]);
  // A copy of the tab still knows the edit that was not sent.
  f.a.historyIndex = 1; f.a.requestText = `${draft}more`;
  f.context.navigateReplayHistory(1);
  assert.deepEqual(f.a.historyEntries.map(f.context.cloneRepeaterHistoryEntry).map(f.context.isUnsentReplayEntry), [false, false, false, true]);
});

test('an edit is kept in a history that is full', () => {
  const f = setup(), limit = f.context.REPEATER_HISTORY_LIMIT;
  const entry = f.a.historyEntries[0];
  f.a.historyEntries = Array.from({ length: limit }, (_, at) => ({ ...entry, requestText: `GET /${at} HTTP/1.1\r\nHost: example.com\r\n\r\n`, notice: 'The server refused.' }));
  f.a.historyIndex = 5; f.a.requestText = 'GET /draft HTTP/1.1\r\nHost: example.com\r\n\r\n';
  f.context.navigateReplayHistory(1);
  assert.match(f.a.requestText, /^GET \/6 /);
  assert.equal(f.a.historyEntries.length, limit);
  assert.match(f.a.historyEntries.at(-1).requestText, /^GET \/draft /);
});
