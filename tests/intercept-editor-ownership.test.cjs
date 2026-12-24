// Production intercept rendering and shipped CM history, with an in-memory view.
// No browser, proxy, or target traffic is started.
const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const { editorFixture, source, CM } = require('./replay-editor-fixture.cjs');

function fixture(mode) {
  const f = editorFixture(), { state, context, els } = f;
  const element = () => ({ value: '', innerHTML: '', textContent: '', querySelectorAll: () => [], classList: { toggle() {} } });
  for (const name of ['interceptTableBody', 'responseInterceptTableBody', 'interceptDetailTitle',
    'interceptMeta', 'forwardInterceptButton', 'dropInterceptButton', 'forwardResponseInterceptButton',
    'dropResponseInterceptButton', 'interceptRequestCM', 'interceptResponseCM', 'interceptSearchInput']) els[name] = element();
  els.interceptSearchMeta = null; state.interceptDrafts = new Map();
  Object.assign(context, { escapeHtml: String, formatTimestamp: String, formatHeldTime: String });
  for (const name of ['renderIntercepts', 'renderResponseIntercepts', 'writeRows', 'displayHost', 'extractHostPort', 'defaultSummaryPortForScheme', 'getVisibleRequestInterceptSummaries',
    'getInterceptDraftRecovery', 'captureInterceptDraftRecoveryOwners', 'handleInterceptDraftReadFailure', 'takeInterceptDraftRecovery', 'interceptQueueSpec', 'interceptDraft', 'keepInterceptDraft',
    'selectInterceptQueueItem', 'getInterceptDetailRead', 'updateInterceptDetailFeedback', 'retrySelectedInterceptDetail', 'updateInterceptQueueSelectionStatus', 'scrollSelectedInterceptRowIntoView',
    'getVisibleResponseInterceptSummaries', 'reconcileRequestInterceptSelection', 'reconcileResponseInterceptSelection',
    'setInterceptPaneContent', 'buildEditableRawResponse', 'updateInterceptSearch', 'activeInterceptCMKey']) {
    vm.runInContext(source(name), context);
  }
  const record = id => ({ id, scheme: 'https', peer_addr: '127.0.0.1:1', host: 'example.com', method: 'GET',
    path: `/${id}`, status: 200, started_at: '2026-01-01',
    request: { scheme: 'https', host: 'example.com', port: 443, method: 'GET', path: `/${id}`, headers: [], body: '', body_encoding: 'utf8' },
    response: { status: 200, headers: [], body: id, body_encoding: 'utf8' } });
  f.a = record('a'); f.b = record('b');
  state.interceptQueueTab = mode; state.intercepts = [f.a, f.b]; state.responseIntercepts = [f.a, f.b];
  const prefix = mode === 'request' ? 'selectedIntercept' : 'selectedResponseIntercept';
  const seed = mode === 'request' ? 'interceptEditorSeedId' : 'responseInterceptEditorSeedId';
  f.render = mode === 'request' ? context.renderIntercepts : context.renderResponseIntercepts;
  f.cv = () => context.getCMView(mode === 'request' ? 'interceptReq' : 'interceptRes');
  f.select = record => {
    state[prefix + 'Id'] = record.id; state[prefix + 'Record'] = null; state[seed] = null; f.render();
    state[prefix + 'Record'] = record; f.render();
  };
  f.reseed = () => { state[seed] = null; f.render(); };
  f.edit = text => f.cv().view.dispatch({ changes: { from: f.cv().view.state.doc.length, insert: text }, userEvent: 'input.type' });
  f.undo = () => CM.undo(f.cv().view); f.redo = () => CM.redo(f.cv().view);
  f.select(f.a);
  return f;
}

for (const mode of ['request', 'response']) {
  for (const identical of [false, true]) test(`${mode}: selecting ${identical ? 'identical' : 'different'} held message retires Undo`, () => {
    const f = fixture(mode); f.edit('old draft'); const old = f.cv();
    if (identical) {
      assert.equal(f.undo(), true); // Same displayed text, but old Redo still exists.
      f.b.request = f.a.request; f.b.response = f.a.response;
    }
    f.select(f.b); const baseline = f.cv().getContent();
    assert.notEqual(f.cv(), old); assert.equal(old.view.destroyed, true);
    assert.equal(f.undo(), false); assert.equal(f.redo(), false); assert.equal(f.cv().getContent(), baseline);
    f.edit('new draft'); assert.equal(f.undo(), true); assert.equal(f.cv().getContent(), baseline);
  });
  for (const boundary of ['session', 'workspace', 'A-B-A']) test(`${mode}: ${boundary} retires identical held-record history`, () => {
    const f = fixture(mode); f.edit('old draft'); const old = f.cv();
    if (boundary === 'session') f.state.activeSession = { id: 'session-b' };
    if (boundary === 'workspace') f.context.workspaceStateGeneration++;
    if (boundary === 'A-B-A') {
      f.state.activeSession = { id: 'session-b' }; f.context.workspaceStateGeneration++; f.reseed();
      f.state.activeSession = { id: 'session-a' }; f.context.workspaceStateGeneration++;
    }
    f.reseed(); const baseline = f.cv().getContent();
    assert.notEqual(f.cv(), old); assert.equal(old.view.destroyed, true);
    assert.equal(f.undo(), false); assert.equal(f.redo(), false); assert.equal(f.cv().getContent(), baseline);
  });
  test(`${mode}: same held record polling and search preserve local Undo and focus`, () => {
    const f = fixture(mode), baseline = f.cv().getContent(), cv = f.cv();
    f.edit('local draft'); const edited = cv.getContent(); cv.view.focus();
    f.els.interceptSearchMeta = { innerHTML: '' }; f.els.interceptSearchInput.value = 'draft';
    f.render(); f.context.updateInterceptSearch(); f.render();
    assert.equal(f.cv(), cv); assert.equal(cv.getContent(), edited); assert.equal(cv.view.hasFocus, true);
    assert.equal(f.undo(), true); assert.equal(cv.getContent(), baseline);
    assert.equal(f.redo(), true); assert.equal(cv.getContent(), edited);
  });
}

for (const mode of ['request', 'response']) test(`${mode}: actual CM construction updates empty/loading/error placeholders without touching a loaded draft`, () => {
  const f = fixture(mode), created = [];
  const createBaseExtensions = f.context.createBaseExtensions;
  f.context.createBaseExtensions = options => {
    created.push(options.placeholder || '');
    return createBaseExtensions(options);
  };
  const response = mode === 'response';
  const queue = response ? 'responseIntercepts' : 'intercepts';
  const selected = response ? 'selectedResponseIntercept' : 'selectedIntercept';
  const prefix = response ? 'responseIntercept' : 'intercept';
  f.state[queue] = []; f.render();
  // The title already says nothing is selected; the editor stays blank.
  assert.equal(created.at(-1), '');
  f.state[queue] = [f.a]; f.render();
  assert.equal(created.at(-1), `Loading selected ${mode} details…`);
  f.state[prefix + 'DetailGeneration'] = 1;
  f.state[prefix + 'DetailRead'] = { id: f.a.id, sessionId: f.state.activeSession.id, generation: 1, pending: false, error: true };
  f.render(); assert.equal(created.at(-1), `Could not load ${mode} details. Use Retry detail.`);
  const errorView = f.cv(), builds = created.length;
  f.render(); assert.equal(f.cv(), errorView); assert.equal(created.length, builds);
  Object.assign(f.state[prefix + 'DetailRead'], { pending: true, showPending: true });
  f.render(); assert.equal(created.at(-1), `Loading selected ${mode} details…`);
  f.state[selected + 'Record'] = f.a;
  Object.assign(f.state[prefix + 'DetailRead'], { pending: false, error: false });
  f.render(); assert.equal(created.at(-1), '');
  f.edit('local draft'); const loaded = f.cv(), draft = loaded.getContent(), loadedBuilds = created.length;
  Object.assign(f.state[prefix + 'DetailRead'], { pending: true, showPending: false });
  f.render(); assert.equal(f.cv(), loaded); assert.equal(f.cv().getContent(), draft); assert.equal(created.length, loadedBuilds);
});

for (const mode of ['request', 'response']) {
  test(`${mode}: actual CM line normalization does not turn untouched text into a recovery draft`, () => {
    const f = fixture(mode);
    f.a[mode].body = 'first\r\nsecond\rthird';
    f.select(f.a);
    assert.match(f.cv().getContent(), /first\nsecond\nthird/);
    f.context.handleInterceptDraftReadFailure(mode, 503, {
      capture: true, owners: f.context.captureInterceptDraftRecoveryOwners(),
    });
    assert.equal(f.state[mode === 'request' ? 'interceptDraftRecovery' : 'responseInterceptDraftRecovery'], null);
  });

  test(`${mode}: actual CM restores text alone after unavailable detail, never retired Undo or Redo`, () => {
    // Recovery keeps the exact text, CRLF included, so a binary body's bytes survive.
    const f = fixture(mode); f.edit('local synthetic draft');
    const text = f.cv().getText(), old = f.cv();
    const recordKey = mode === 'request' ? 'selectedInterceptRecord' : 'selectedResponseInterceptRecord';
    const recoveryKey = mode === 'request' ? 'interceptDraftRecovery' : 'responseInterceptDraftRecovery';
    f.context.handleInterceptDraftReadFailure(mode, 503, {
      capture: true, owners: f.context.captureInterceptDraftRecoveryOwners(),
    });
    assert.equal(f.state[recoveryKey].text, text);
    f.state[recordKey] = null; f.render();
    assert.equal(f.cv().getContent(), ''); assert.equal(old.view.destroyed, true);
    f.state[recordKey] = f.a; f.render();
    assert.equal(f.cv().getText(), text); assert.equal(f.state[recoveryKey], null);
    assert.equal(f.undo(), false); assert.equal(f.redo(), false);
  });
}

// CodeMirror first draws what it leaves out of a long wrapped line as one box as
// wide as that text, and WebKit's layout of it froze the app for minutes. It
// draws it as height once the gaps change, which a cursor inside one does.
test('the gap in a long line is drawn again at once, in a new editor and in one that comes back', () => {
  const f = fixture('request'), Base = f.context.CM.EditorView;
  f.context.CM.EditorView = class extends Base {
    constructor(config) {
      super(config);
      const { doc } = this.state, line = doc.line(doc.lines), dispatch = this.dispatch;
      this.viewState = { lineGaps: line.length >= 20000 ? [{ from: line.from + 10000, to: line.to }] : [] };
      this.dispatch = (...specs) => {
        dispatch(...specs);
        const [gap] = this.viewState.lineGaps, { head } = this.state.selection.main;
        if (gap && head > gap.from && head < gap.to) this.redrawn = true;
      };
    }
  };
  f.b.request.body = 'A'.repeat(50000);
  f.select(f.b);
  assert.equal(f.cv().view.redrawn, true);
  assert.equal(f.cv().view.state.selection.main.head, 0, 'the cursor stays where it was');
  assert.equal(f.undo(), false, 'it is no edit');
  f.edit('typed');
  const CodeView = vm.runInContext('SniperCodeView', f.context), before = f.cv().view.state;
  const back = new CodeView({}, {}, before);
  assert.equal(back.view.redrawn, true);
  assert.equal(back.view.state.selection.main.head, before.selection.main.head);
  assert.equal(CM.undo(back.view), true);
  assert.doesNotMatch(back.getText(), /typed/);
  f.select(f.a);
  assert.equal(f.cv().view.redrawn, undefined, 'short lines have no gap');
});
