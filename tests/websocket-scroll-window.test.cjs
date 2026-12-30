const assert = require("node:assert/strict");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const constants = Object.fromEntries(Array.from(appSource.matchAll(
  /^const (WEBSOCKET_(?:MAX_RENDERED_(?:SESSION|FRAME)_ROWS|(?:SESSION|FRAME)_(?:ROW_HEIGHT|BUFFER_ROWS))) = (\d+);$/gm,
), ([, name, value]) => [name, Number(value)]));

function createFixture(kind, { headerHeight = 27, leadingHeight = 0, rowCount = 2000, scrollTop } = {}) {
  const rowHeight = 27;
  const viewportHeight = 300;
  const bottom = Math.max(0, headerHeight + leadingHeight + rowCount * rowHeight - viewportHeight);
  const shell = { clientHeight: viewportHeight, scrollTop: scrollTop ?? bottom };
  const table = {
    closest: () => shell,
    tHead: headerHeight ? { getBoundingClientRect: () => ({ height: headerHeight }) } : null,
  };
  const context = loadFunctions([
    "websocketRenderedSessionWindow", "websocketRenderedFrameWindow", "websocketFramesShell",
  ], {
    ...constants,
    document: { querySelector: () => table },
    els: { websocketFramesBody: { closest: (selector) => selector === "table" ? table : shell } },
    measuredWebsocketSessionRowHeight: rowHeight,
    measuredWebsocketFrameRowHeight: rowHeight,
  });
  const rows = Array.from({ length: rowCount }, (_, index) => ({ index }));
  const render = () => kind === "sessions"
    ? context.websocketRenderedSessionWindow(rows)
    : context.websocketRenderedFrameWindow(rows, { leadingHeight });
  return { shell, bottom, render, context, rows };
}

for (const kind of ["sessions", "frames"]) {
  for (const headerHeight of [27, 38]) {
    test(`the last ${kind} row remains fully visible with a ${headerHeight}px header`, () => {
      const { shell, bottom, render } = createFixture(kind, { headerHeight });
      const result = render();
      assert.equal(shell.scrollTop, bottom);
      assert.equal(result.endIdx, 2000);
      assert.equal(result.bottomPadding, 0);
      render();
      assert.equal(shell.scrollTop, bottom, "repeated renders must not pull the viewport up");
    });
  }

  test(`${kind} clamp stale scroll after the window becomes shorter`, () => {
    const { shell, bottom, render } = createFixture(kind, { scrollTop: 100000 });
    render();
    assert.equal(shell.scrollTop, bottom);
  });

  test(`${kind} preserve headerless geometry`, () => {
    const { shell, bottom, render } = createFixture(kind, { headerHeight: 0 });
    render();
    assert.equal(shell.scrollTop, bottom);
  });

  test(`${kind} keep short unvirtualized lists unchanged`, () => {
    const { shell, render } = createFixture(kind, { rowCount: 5 });
    const result = render();
    assert.equal(shell.scrollTop, 0);
    assert.equal(result.startIdx, 0);
    assert.equal(result.endIdx, 5);
  });
}

// "Load older frames" is a button in the first row, and drawing that again took
// the list to its top in WebKit.
test("a list of frames that is drawn whole says where it was", () => {
  const { shell, context, rows } = createFixture("frames", { rowCount: 1000, scrollTop: 1500 });
  assert.equal(context.websocketRenderedFrameWindow(rows, { scrollTop: 1500 }).scrollTop, 1500);
  assert.equal(shell.scrollTop, 1500);
  const draw = appSource.match(/^function renderWebsocketFrameTable[^]*?^}/m)[0];
  assert.match(draw, /innerHTML = [^]*Number\.isFinite\(frameWindow\.scrollTop\)[^]*frameShell\.scrollTop = frameWindow\.scrollTop;/);
});

test("frame scrolling includes both the header and the older-frame notice", () => {
  const { shell, bottom, render } = createFixture("frames", { headerHeight: 38, leadingHeight: 27 });
  const result = render();
  assert.equal(shell.scrollTop, bottom);
  assert.equal(result.endIdx, 2000);
  assert.equal(result.bottomPadding, 0);
});

// The detail that opens makes the list shorter, so the row that opened it can be past its edge by then.
test("the open frame is brought into view after its detail has taken its room", () => {
  const steps = [], frames = [{ index: 0 }, { index: 1 }];
  const row = { dataset: { frameIndex: "1" }, classList: { add() {}, remove() {} }, scrollIntoView: () => steps.push("reveal") };
  const context = loadFunctions(["selectWebsocketFrameRow", "moveFrameSelection", "clamp"], {
    state: { selectedFrameIdx: 0 }, getWebsocketFrames: () => frames, WEBSOCKET_MAX_RENDERED_FRAME_ROWS: 20,
    els: { websocketFramesBody: { querySelectorAll: () => [], querySelector: () => row } },
    showFrameDetail: () => steps.push("open"),
  });
  context.selectWebsocketFrameRow(row);
  context.state.selectedFrameIdx = 0;
  context.moveFrameSelection(1);
  assert.deepEqual(steps, ["open", "reveal", "open", "reveal"]);
});
