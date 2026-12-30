// Undo and Redo in Replay's editor over the shipped CodeMirror history: what is
// sent is what the text stood for when it was there before.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { editorFixture, source, CM } = require("./replay-editor-fixture.cjs");

const JSON_BODY = '{"total":3000,"note":"new","a":[1]}';
const FORM = "a=1&total=3000&note=new";
const PARTS = '--b\r\nContent-Disposition: form-data; name="total"\r\n\r\n3000\r\n--b--\r\n';
const request = (type, body, length = body.length) =>
  `PATCH /api/orders/3 HTTP/1.1\r\nHost: example.com\r\nContent-Type: ${type}\r\nContent-Length: ${length}\r\n\r\n${body}`;

// The history joins two changes that come within half a second.
let time = Date.now();
CM.EditorState.create.constructor("return Date")().now = () => time;

function open(text, { view = "pretty", auto = true } = {}) {
  const f = editorFixture(), byId = f.document.getElementById;
  f.document.getElementById = (id) => id === "proxySettingAutoContentLength" ? { checked: auto } : byId(id);
  f.state.replayMessageViews.request = view;
  f.a.requestText = text;
  f.render();
  // A second passes between two edits, or the history takes them for one.
  f.type = (after, insert) => {
    time += 1000;
    const at = f.cv().getContent().indexOf(after) + after.length;
    assert.ok(at >= after.length, `${after} is in the editor`);
    f.cv().view.dispatch({ changes: { from: at, insert }, userEvent: "input.type" });
  };
  return f;
}
const length = (text) => Number(/Content-Length: (\d+)/.exec(text)[1]);
const body = (text) => text.slice(/\r?\n\r?\n/.exec(text).index).replace(/^\r?\n\r?\n/, "");

for (const [type, text] of [["application/json", JSON_BODY], ["application/x-www-form-urlencoded", FORM], ["multipart/form-data; boundary=b", PARTS]]) {
  for (const view of ["pretty", "raw"]) for (const auto of [true, false]) {
    test(`${type}, ${view}, auto Content-Length ${auto ? "on" : "off"}: Undo gives the captured bytes, Redo each edit`, () => {
      const captured = request(type, text), f = open(captured, { view, auto });
      const drafts = [f.a.requestText], shown = [f.cv().getText()];
      for (const insert of ["9", "88", "777"]) {
        f.type("3000", insert);
        drafts.push(f.a.requestText); shown.push(f.cv().getText());
        if (auto) assert.equal(length(f.a.requestText), body(f.a.requestText).length);
      }
      for (let step = 2; step >= 0; step -= 1) {
        assert.equal(f.undo(), true);
        assert.equal(f.cv().getText(), shown[step]);
        assert.equal(f.a.requestText, drafts[step], `after ${3 - step} undos`);
      }
      assert.equal(f.a.requestText, captured);
      assert.equal(f.undo(), false, "nothing is left to undo");
      for (let step = 1; step <= 3; step += 1) {
        assert.equal(f.redo(), true);
        assert.equal(f.cv().getText(), shown[step]);
        assert.equal(f.a.requestText, drafts[step], `after ${step} redos`);
      }
      assert.equal(f.redo(), false);
    });
  }
}

test("Undo gives back a Content-Length that the person typed, and Redo the counted one", () => {
  for (const view of ["pretty", "raw"]) {
    const f = open(request("application/x-www-form-urlencoded", FORM), { view });
    f.type("Content-Length: 23", "0");
    const typed = f.a.requestText;
    assert.equal(length(typed), 230);
    f.type("3000", "9");
    const counted = f.a.requestText;
    assert.equal(length(counted), 24);
    f.undo();
    assert.equal(f.a.requestText, typed);
    f.redo();
    assert.equal(f.a.requestText, counted);
  }
});

test("another method in Pretty is undone to the captured bytes", () => {
  const captured = request("application/json", JSON_BODY), f = open(captured);
  for (const name of ["changeReplayMethod", "syncReplayRequestEditorForTab", "getReplayTabById", "requestTextWithMethod"]) vm.runInContext(source(name), f.context);
  f.context.changeReplayMethod("PUT", f.a.id);
  assert.equal(f.a.requestText, captured.replace(/^PATCH/, "PUT"));
  assert.equal(f.undo(), true);
  assert.equal(f.a.requestText, captured);
  assert.equal(f.redo(), true);
  assert.equal(f.a.requestText, captured.replace(/^PATCH/, "PUT"));
});

// The next letter went before the method: "qPUT".
test("the caret stays where it was when a menu changes the request", () => {
  for (const view of ["pretty", "raw"]) {
    const f = open(request("application/json", JSON_BODY), { view });
    for (const name of ["changeReplayMethod", "syncReplayRequestEditorForTab", "getReplayTabById", "requestTextWithMethod"]) vm.runInContext(source(name), f.context);
    const at = f.cv().getContent().indexOf("Host:");
    f.cv().view.dispatch({ selection: { anchor: at } });
    f.context.changeReplayMethod("PUT", f.a.id);
    assert.equal(f.cv().view.state.selection.main.anchor, at - 2, "PUT is two letters shorter than PATCH");
  }
});

test("a switch between Raw and Pretty is nothing to undo, and leaves what there is to redo", () => {
  for (const [from, to] of [["pretty", "raw"], ["raw", "pretty"]]) {
    const captured = request("application/json", JSON_BODY), f = open(captured, { view: from });
    f.state.replayMessageViews.request = to;
    f.context.renderReplayViewContent("request");
    assert.equal(f.undo(), false, `${from} to ${to}`);
    f.type("3000", "9");
    const edited = f.a.requestText;
    f.undo();
    assert.equal(f.undo(), false);
    assert.equal(f.a.requestText, captured);
    assert.equal(f.redo(), true);
    assert.equal(f.a.requestText, edited);
  }
});

// A person looks for longer than the history joins two changes.
test("a look at the other view and back leaves each edit one step to undo and to redo", () => {
  for (const [from, to] of [["raw", "pretty"], ["pretty", "raw"]]) {
    const captured = request("application/json", JSON_BODY), f = open(captured, { view: from });
    const drafts = [captured];
    const look = () => {
      for (const view of [to, from]) {
        time += 2000;
        f.state.replayMessageViews.request = view;
        f.context.renderReplayViewContent("request");
        assert.equal(f.a.requestText, drafts.at(-1));
      }
      time += 2000;
    };
    for (const insert of ["9", "88"]) {
      f.type("3000", insert);
      drafts.push(f.a.requestText);
      look(); look();
    }
    const shown = f.cv().getText();
    for (const draft of [drafts[1], captured]) {
      assert.equal(f.undo(), true);
      assert.equal(f.a.requestText, draft, from);
    }
    assert.equal(f.undo(), false);
    for (const draft of drafts.slice(1)) {
      assert.equal(f.redo(), true);
      assert.equal(f.a.requestText, draft, from);
    }
    assert.equal(f.redo(), false);
    assert.equal(f.cv().getText(), shown);
    // What was undone is there to redo after a look as well.
    f.undo();
    drafts.pop();
    look();
    assert.equal(f.redo(), true);
  }
});

// Raw shows what is sent, so a text that Pretty laid out cannot stay there.
test("an edit made in Pretty and undone in Raw leaves the captured text in both", () => {
  const captured = request("application/json", JSON_BODY), f = open(captured);
  f.type("3000", "9");
  f.state.replayMessageViews.request = "raw";
  f.context.renderReplayViewContent("request");
  assert.equal(f.undo(), true);
  assert.equal(f.a.requestText, captured);
  assert.equal(f.cv().getText(), captured);
});

test("the response of the sent request is back once each edit is undone", () => {
  const f = open(request("application/json", JSON_BODY));
  const answer = { id: "answer", response: { headers: [], body_preview: "" } };
  f.a.responseRecord = answer;
  const entry = { ...f.context.cloneRepeaterHistoryEntry({ request: f.a.baseRequest, requestText: f.a.requestText, responseRecord: answer }),
    targetScheme: f.a.targetScheme, targetHost: f.a.targetHost, targetPort: f.a.targetPort };
  f.a.historyEntries = [entry]; f.a.historyIndex = 0;
  assert.equal(f.context.replayTabIsAt(f.a, entry), true);
  f.type("3000", "9");
  assert.equal(f.a.responseRecord, null);
  f.undo();
  assert.equal(f.a.responseRecord?.id, "answer");
});
