// Passive lifecycle/save races only. Fetches are deferred VM fixtures; no server
// starts and no replay/request execution or live connection is exercised.
const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const { fixture, deferred } = require('./replay-workspace-fixture.cjs');
const { appSource } = require('./frontend-test-helpers.cjs');
const settled = () => new Promise(resolve => setImmediate(resolve));

function setup() {
  const f = fixture();
  f.old = f.tab('old'); f.b = f.tab('B'); f.otherB = f.tab('other B');
  f.seed([f.old]);
  f.sessionB = f.remote([f.b, f.otherB], 3); f.sessionB.session_id = 'session-b';
  for (const name of ['reloadSessionWorkspace', 'loadSessions',
    'loadWorkspaceState', 'retireFindingActionProgress', 'applyWorkspaceState', 'toggleReplayTabPin', 'commitReplayTabRename']) {
    vm.runInContext(appSource.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^\\}`, 'm'))[0], f.context);
  }
  f.errors = [];
  Object.assign(f.context, {
    sessionsLoadGeneration: 0, sessionsAppliedLoadGeneration: 0, resetFindingsUiState() {},
    handleWorkspaceActionError: error => f.errors.push(error),
    requireOkResponse: async response => assert.equal(response.ok, true),
    keepPlace() {}, loadTransactionsWhereLeft: () => f.context.loadTransactions(false), keepUnsavedEdits() {}, showSearches() {}, restoreUnsavedEdits() {},
    flushSequenceDraft: async () => true, flushAllPendingAnnotations: async () => {},
    cleanupWsReplayTabsBeforeStateReset: async () => {}, loadSettings: async () => {},
    renderDashboard() {}, normalizeFuzzerAttackRecord: () => null,
    setFuzzerAttackRecord() {}, fuzzerWorkspaceAttackRecordId: () => null,
    clearReplaySendInFlight() {}, closeContextMenu() {}, refreshTimer: null,
    loadTransactions: async () => {}, loadIntercepts: async () => {}, loadResponseIntercepts: async () => {},
    loadInterceptRules: async () => {}, loadWebsockets: async () => {}, loadEventLog: async () => {},
    loadMatchReplaceRules: async () => {}, loadSequences: async () => {}, loadTargetSiteMap: async () => {},
    refreshScannerQuickToggle: async () => {}, connectEvents() {}, renderToolPanels: () => f.syncDom(),
  });
  // Execute the production workspace reset prefix, omitting unrelated panels.
  // The actual loader below still hydrates the new tabs and advances generation.
  const start = appSource.indexOf('function resetSessionScopedUiState() {');
  const end = appSource.indexOf('  clearHistoryBackfill();', start);
  assert.ok(end > start);
  vm.runInContext(`${appSource.slice(start, end)}\n}`, f.context);
  return f;
}

// Force accepted hydration boundaries independently of session-action preflight.
// Real actions now retain post-dispatch edits instead of resetting them; these
// fixtures isolate the save loop if a reload is already accepted for other reasons.
function startReload(f) {
  const gate = deferred();
  const reloading = gate.promise.then(() => f.context.reloadSessionWorkspace({ cleanupBeforeReset: false }));
  return { gate, reloading };
}

async function finishReload(f, pending, snapshot = f.sessionB) {
  const index = f.requests.length;
  pending.gate.resolve(); await settled();
  assert.equal(f.requests[index].url, '/api/sessions');
  f.succeed(index, [{ id: snapshot.session_id, name: snapshot.session_id, active: true }]);
  await settled();
  assert.equal(f.requests[index + 1].url, `/api/workspace-state?session_id=${snapshot.session_id}`);
  f.succeed(index + 1, snapshot); await pending.reloading;
  assert.equal(f.state.activeSession.id, snapshot.session_id);
}

test('a panel that cannot be read leaves the shown session its event stream and its tools', async () => {
  const f = setup(), done = [];
  Object.assign(f.context, {
    loadSequences: async () => { throw new Error('synthetic panel failure'); },
    connectEvents: () => done.push('events'), renderToolPanels: () => done.push('tools'),
  });
  const switching = startReload(f), index = f.requests.length;
  switching.gate.resolve(); await settled();
  f.succeed(index, [{ id: 'session-b', name: 'session-b', active: true }]); await settled();
  f.succeed(index + 1, f.sessionB);
  await assert.rejects(switching.reloading, /synthetic panel failure/);
  assert.equal(f.state.activeSession.id, 'session-b');
  assert.deepEqual(done, ['events', 'tools']);
});

function settleOldSave(f, index, outcome) {
  if (outcome === 'success') f.succeed(index, { session_id: 'session-a', revision: 11 });
  else f.requests[index].reject(new Error('old session save failed'));
}

for (const oldOutcome of ['success', 'failure']) {
  for (const currentOutcome of ['success', 'failure']) {
    test(`new session pin, rename and close await their own ${currentOutcome} after old ${oldOutcome}`, async () => {
      const f = setup(), switching = await startReload(f);
      // The accepted reload is held at a synthetic boundary while old workspace
      // metadata begins its real save. No session-action safety guard is bypassed.
      f.context.toggleReplayTabPin(f.old.id);
      assert.equal(JSON.parse(f.requests[0].options.body).session_id, 'session-a');
      await finishReload(f, switching);
      assert.equal(f.context.workspaceStateGeneration, 2);
      const closingTab = f.state.replayTabs.find(tab => tab.id === f.b.id);
      const other = f.state.replayTabs.find(tab => tab.id === f.otherB.id);
      const draft = 'GET /unsaved-new-session-draft HTTP/1.1\r\nHost: example.com\r\n\r\n';
      f.els.replayRequestHighlight.innerText = draft;
      f.context.toggleReplayTabPin(other.id);
      f.state.replayRenamingTabId = other.id;
      f.context.commitReplayTabRename(other.id, 'new label');
      const closing = f.context.closeRepeaterTab(closingTab.id);
      let closeSettled = false; closing.then(() => { closeSettled = true; });
      assert.equal(closingTab.requestText, draft);
      assert.equal(f.requests.length, 3, 'all three new actions join the old loop');
      const renders = f.renders.length;
      settleOldSave(f, 0, oldOutcome); await settled();
      assert.equal(closeSettled, false, 'the old response cannot confirm the new close');
      assert.equal(f.requests.length, 4, 'new waiters share one serialized current POST');
      assert.equal(f.renders.length, renders, 'old metadata callbacks cannot redraw this session');
      assert.equal(f.errors.length, 0);
      assert.equal(f.state.workspaceRevision, 3);
      assert.equal(f.context.workspacePendingReplayCloses.has(closingTab.id), true);
      const snapshot = JSON.parse(f.requests[3].options.body);
      assert.equal(snapshot.session_id, 'session-b');
      assert.equal(snapshot.replay.tabs.some(tab => tab.id === closingTab.id), false);
      assert.equal(snapshot.replay.tabs[0].pinned, true);
      assert.equal(snapshot.replay.tabs[0].custom_label, 'new label');
      if (currentOutcome === 'success') f.succeed(3, { session_id: 'session-b', revision: 4 });
      else f.requests[3].reject(new Error('current session save failed'));
      await closing; await settled();
      assert.equal(f.context.workspacePendingReplayCloses.size, 0);
      assert.equal(f.state.replayTabs.includes(closingTab), currentOutcome === 'failure');
      assert.equal(f.context.workspaceSaveConflictPending, currentOutcome === 'failure');
      if (currentOutcome === 'failure') {
        assert.equal(closingTab.requestText, draft);
        assert.equal(other.pinned, false); assert.equal(other.customLabel, 'other B');
      } else {
        assert.equal(other.pinned, true); assert.equal(other.customLabel, 'new label');
        assert.equal(f.state.workspaceRevision, 4); assert.equal(f.context.workspaceSaveDirty, false);
      }
    });
  }

  test(`repeated forced hydrations preserve only the current close after old ${oldOutcome}`, async () => {
    const f = setup(), c = f.tab('C'), otherC = f.tab('other C');
    const sessionC = f.remote([c, otherC], 7); sessionC.session_id = 'session-c';
    const switchB = await startReload(f), switchC = await startReload(f);
    f.context.toggleReplayTabPin(f.old.id);
    await finishReload(f, switchB);
    f.els.replayRequestHighlight.innerText = 'GET /B-draft HTTP/1.1';
    const closeB = f.context.closeRepeaterTab(f.b.id);
    await finishReload(f, switchC, sessionC);
    assert.equal(f.context.workspaceStateGeneration, 4);
    const closingTab = f.state.replayTabs.find(tab => tab.id === c.id);
    f.els.replayRequestHighlight.innerText = 'GET /C-draft HTTP/1.1';
    f.context.toggleReplayTabPin(otherC.id);
    const closeC = f.context.closeRepeaterTab(c.id);
    let closeSettled = false; closeC.then(() => { closeSettled = true; });
    const renders = f.renders.length;
    settleOldSave(f, 0, oldOutcome); await settled(); await closeB;
    assert.equal(closeSettled, false); assert.equal(f.requests.length, 6);
    assert.equal(f.renders.length, renders); assert.equal(f.errors.length, 0);
    assert.equal(f.state.workspaceRevision, 7);
    assert.equal(JSON.parse(f.requests[5].options.body).session_id, 'session-c');
    f.requests[5].reject(new Error('current close failed')); await closeC;
    assert.equal(f.state.replayTabs.includes(closingTab), true);
    assert.equal(closingTab.requestText, 'GET /C-draft HTTP/1.1');
    assert.equal(f.state.replayTabs.some(tab => tab.id === f.b.id), false);
    assert.equal(f.context.workspaceSaveConflictPending, true);
    assert.equal(f.context.workspacePendingReplayCloses.size, 0);
  });

  for (const waitingOn of ['first save', 'bypassed retry']) {
    test(`old bypass options cannot touch a newer conflict after ${waitingOn} ${oldOutcome}`, async () => {
      const f = setup(), switching = await startReload(f);
      f.context.scheduleWorkspaceStateSave();
      const flushing = f.context.flushWorkspaceState({ sessionId: 'session-a', bypassExpectedActiveSessionGuard: true });
      const result = flushing.then(() => null, error => error);
      let oldIndex = 0;
      if (waitingOn === 'bypassed retry') {
        f.requests[0].resolve({ ok: false, status: 409, json: async () => ({ error: 'active session changed' }) });
        await settled(); oldIndex = 1;
        assert.equal(f.requests.length, 2);
        assert.equal(JSON.parse(f.requests[1].options.body).session_id, 'session-a');
      }
      await finishReload(f, switching);
      const latest = { error: 'active session changed', current_session_id: 'session-c' };
      f.context.workspaceSaveConflictPending = true;
      f.context.workspaceSaveConflictLatest = latest;
      f.context.workspaceSaveDirty = true;
      const requests = f.requests.length, baseline = f.context.workspaceSaveCommittedSnapshot;
      settleOldSave(f, oldIndex, oldOutcome); await settled();
      assert.equal(f.requests.length, requests, 'old options must never POST new tab data under the old session ID');
      assert.equal(await result, null, 'an old caller must not receive the new workspace conflict');
      assert.equal(f.context.workspaceSaveConflictPending, true);
      assert.equal(f.context.workspaceSaveConflictLatest, latest);
      assert.equal(f.context.workspaceSaveCommittedSnapshot, baseline);
      assert.equal(f.state.workspaceRevision, 3); assert.equal(f.context.workspaceSaveDirty, true);
      assert.equal(f.context.workspaceSaveLoopPromise, null);
    });
  }
}
