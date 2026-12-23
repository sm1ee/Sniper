// A large message must not freeze the window: the editor draws what is on
// screen, whether it was on screen when its text came or not.
const assert = require("node:assert/strict");
const test = require("node:test");
const { openEditor } = require("./editor-view-fixture.cjs");

const large = `HTTP/1.1 200 OK\nContent-Type: text/html\n\n${"<p>twenty characters.</p>\n".repeat(40000)}`; // 1 MB

for (const set of ["setContent", "setContentPreservingSelection"]) {
  test(`${set} draws few lines of a large text in a hidden editor`, () => {
    const page = openEditor();
    page.editor.setContent("GET / HTTP/1.1\nHost: example.com\n\n");
    page.settle();
    page.show(false);
    assert.equal(page.view.inView, false);
    page.editor[set](large);
    page.settle();
    assert.ok(page.drawnLines() < 200, `${page.drawnLines()} lines drawn while hidden`);
    assert.equal(page.view.inView, false, "it is still hidden");
    assert.equal(page.editor.getText(), large);
    page.show(true);
    assert.equal(page.view.inView, true);
    page.scrollTo(140000);
    assert.ok(page.drawnLines() < 200);
    assert.equal(page.view.state.doc.lineAt(page.view.viewport.from).number > 9000, true, "it scrolls once it is shown");
  });
}
