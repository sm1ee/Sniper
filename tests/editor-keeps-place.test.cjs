// An answer that is still open grows under the person who reads it: the place,
// the selection and the match of the search stay where they are.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource } = require("./frontend-test-helpers.cjs");
const { openEditor } = require("./editor-view-fixture.cjs");

test("a text that grows moves neither the place nor the selection nor the search", () => {
  const page = openEditor(), { context, editor, view } = page;
  Object.assign(context, { _cmViews: { response: Object.assign(editor, { _hlMode: "http", _editable: false }) } });
  vm.runInContext(appSource.match(/^function updateCodePaneCM\([^]*?^\}/m)[0], context);
  const events = (count) => `HTTP/1.1 200 OK\ncontent-type: text/event-stream\n\n${"data: tick\n\n".repeat(count)}`;
  const update = (count, again) => {
    const found = context.updateCodePaneCM("response", null, events(count), { search: "tick", again });
    page.settle();
    return found.matchCount;
  };
  update(2000, false);
  editor.nextSearchMatch(); editor.nextSearchMatch();
  const from = view.state.doc.line(1000).from;
  view.dispatch({ selection: { anchor: from, head: from + 10 } });
  page.scrollTo(14000);

  assert.equal(update(2001, true), 2001, "the search counts what came");
  assert.equal(editor.getText(), events(2001));
  assert.deepEqual([view.state.selection.main.from, view.state.selection.main.to], [from, from + 10]);
  assert.equal(view.scrollDOM.scrollTop, 14000);
  assert.equal(view.state.field(context.searchDecoField).activeIndex, 1);
  editor.nextSearchMatch();
  assert.equal(view.state.field(context.searchDecoField).activeIndex, 2);

  update(5, false);
  assert.equal(view.state.selection.main.empty, true, "another request starts at its first match");
});
