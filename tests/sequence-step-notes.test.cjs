// What a step sends that its text does not show, and the line endings the
// browser's text field drops. Production functions over plain objects.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const { withLineEndingsOf } = loadFunctions(["withLineEndingsOf"], {});

test("a text field's line breaks get their endings back", () => {
  const source = "POST /up HTTP/1.1\nHost: example.com\n\n--x\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1,2\n3,4\r\n--x--\r\n";
  const shown = source.replace(/\r\n?/g, "\n");
  assert.equal(withLineEndingsOf(source, shown), source);
  // An edit inside a line, a header added above and a line added in the body.
  assert.equal(withLineEndingsOf(source, shown.replace("1,2", "9,9")), source.replace("1,2", "9,9"));
  assert.equal(withLineEndingsOf(source, shown.replace("Host: example.com\n", "Host: example.com\nX-A: 1\n")),
    source.replace("Host: example.com\n", "Host: example.com\nX-A: 1\n"));
  assert.equal(withLineEndingsOf(source, shown.replace("--x--", "new\n--x--")), source.replace("--x--", "new\r\n--x--"));
  assert.equal(withLineEndingsOf(source, shown.replace("\n\n1,2\n3,4", "\n\n1,2")), source.replace("1,2\n3,4", "1,2"));
  assert.equal(withLineEndingsOf(source, `${shown}more\n`), `${source}more\r\n`);
  assert.equal(withLineEndingsOf(source, ""), "");
  assert.equal(withLineEndingsOf("a\nb", "a\nc\nb"), "a\nc\nb");
});

const field = (value) => ({ value, attributes: {}, setAttribute(name, set) { this.attributes[name] = set; },
  focus() { this.focused = true; }, setSelectionRange() {}, scrollIntoView() {} });
const note = () => ({ textContent: "", hidden: true, classList: { toggle(_name, on) { this.owner.hidden = on; } } });
function card(text) {
  const parts = { ".step-scheme": { value: "" }, ".step-request-text": field(text), ".step-target": note(), ".step-server": field(""), "[data-set-target]": note(), ".step-unset": note() };
  for (const part of Object.values(parts)) if (part.classList) part.classList.owner = part;
  return { parts, querySelector: (selector) => parts[selector] || null, querySelectorAll: () => [] };
}
function fixture(steps, texts) {
  const cards = texts.map(card);
  const state = { editingSequence: { id: "s", steps } };
  const context = loadFunctions(["syncSequenceStepFromDom", "sequenceRequestErrorMessage", "keepSequencePaste", "fuzzerRawOffsetForEditorOffset"], {
    state, URL, document: { getElementById: () => ({ querySelectorAll: () => cards }) },
    replayHttpVersionFromText: () => "", buildEditableRawRequest: (request) => request.raw,
    parseEditableRawRequest: (text, request) => ({ ...request, body: text.slice(text.indexOf("\n\n") + 2) }),
  });
  return { state, cards, context };
}

test("a captured multipart body is saved with the line endings it came with", () => {
  const raw = "POST / HTTP/1.1\nHost: example.com\n\n--x\r\n\r\nv\r\n--x--\r\n";
  const f = fixture([{ id: "1", label: "", request: { raw }, extractions: [] }], [raw.replace(/\r\n/g, "\n")]);
  f.context.syncSequenceStepFromDom();
  assert.equal(f.state.editingSequence.steps[0].request_text, raw);
  assert.equal(f.state.editingSequence.steps[0].request.body, "--x\r\n\r\nv\r\n--x--\r\n");
});

test("what is pasted into a step keeps its CRLFs", () => {
  const raw = "POST / HTTP/1.1\nHost: example.com\n\nold";
  const body = "--x\r\n\r\nv\r\n--x--\r\n";
  const f = fixture([{ id: "1", label: "", request: { raw }, extractions: [] }], [raw]), [step] = f.state.editingSequence.steps;
  const area = Object.assign(f.cards[0].parts[".step-request-text"],
    { classList: { contains: (name) => name === "step-request-text" }, closest: () => ({ dataset: { stepIdx: "0" } }) });
  // As a text field does: the event, then the text with "\n" alone, then `input`.
  const paste = (text, from, to = from) => {
    Object.assign(area, { selectionStart: from, selectionEnd: to });
    f.context.keepSequencePaste({ target: area, clipboardData: { getData: () => text } });
    area.value = area.value.slice(0, from) + text.replace(/\r\n?/g, "\n") + area.value.slice(to);
    f.context.syncSequenceStepFromDom();
    return step.request_text;
  };
  const start = raw.indexOf("old"), head = raw.slice(0, start);
  assert.equal(paste(body, start, raw.length), head + body);
  assert.equal(paste("1\r\n2", area.value.indexOf("v"), area.value.indexOf("v") + 1), head + body.replace("v", "1\r\n2"));
  assert.equal(paste("X-A: 1\n", raw.indexOf("Host")), head.replace("Host", "X-A: 1\nHost") + body.replace("v", "1\r\n2"));
  assert.equal(step.request.body, body.replace("v", "1\r\n2"));
});

test("a step has its CRLFs again after Undo and Redo, and keeps those of a drop", () => {
  const lf = (text) => text.replace(/\r\n?/g, "\n");
  const raw = "POST / HTTP/1.1\nHost: example.com\n\nold", body = "--x\r\n\r\nv\r\n--x--\r\n", pasted = raw.replace("old", body);
  const opened = (text) => {
    const f = fixture([{ id: "1", label: "", request: { raw: text }, extractions: [] }], [lf(text)]);
    const area = Object.assign(f.cards[0].parts[".step-request-text"],
      { classList: { contains: (name) => name === "step-request-text" }, closest: () => ({ dataset: { stepIdx: "0" } }) });
    const input = (value, inputType) => {
      area.value = lf(value);
      f.context.keepSequencePaste({ type: "input", target: area, inputType });
      f.context.syncSequenceStepFromDom();
      return f.state.editingSequence.steps[0].request_text;
    };
    return { ...f, area, input };
  };

  const f = opened(raw);
  Object.assign(f.area, { selectionStart: 0, selectionEnd: raw.length });
  f.context.keepSequencePaste({ type: "paste", target: f.area, clipboardData: { getData: () => pasted } });
  assert.equal(f.input(pasted, "insertFromPaste"), pasted);
  assert.equal(f.input(raw, "historyUndo"), raw);
  assert.equal(f.input(pasted, "historyRedo"), pasted);

  const captured = opened(pasted);
  assert.equal(captured.input("", "deleteContentBackward"), "");
  assert.equal(captured.input(pasted, "historyUndo"), pasted);

  // The field selects what was dropped, and says only then where it went.
  const drop = opened(raw), at = raw.indexOf("old");
  drop.context.keepSequencePaste({ type: "drop", target: drop.area, dataTransfer: { getData: () => body } });
  Object.assign(drop.area, { selectionStart: at, selectionEnd: at + lf(body).length });
  assert.equal(drop.input(raw.replace("old", `${body}old`), "insertFromDrop"), raw.replace("old", `${body}old`));
});

test("a step says where it connects when that is not its host", () => {
  const request = { raw: "GET / HTTP/1.1\nHost: www.example.com", scheme: "https", host: "www.example.com" };
  const target = { scheme: "https", host: "origin.example.com", port: "443" };
  const f = fixture([
    { id: "1", request: { ...request }, target, extractions: [] },
    { id: "2", request: { ...request }, target: { ...target, host: "www.example.com" }, extractions: [] },
    { id: "3", request: { ...request }, target: null, extractions: [] },
  ], [request.raw, request.raw, request.raw]);
  f.context.renderSequenceStepNotes();
  assert.equal(f.cards[0].parts[".step-target"].hidden, false);
  assert.equal(f.cards[0].parts[".step-server"].value, "https://origin.example.com");
  assert.equal(f.cards[1].parts[".step-target"].hidden, true);
  assert.equal(f.cards[2].parts[".step-target"].hidden, true);
  // The host is edited away from the target the step was made with.
  f.state.editingSequence.steps[1].request.host = "staging.example.com";
  f.context.renderSequenceStepNotes();
  assert.equal(f.cards[1].parts[".step-target"].hidden, false);
});

test("a step goes to the server that is typed for it", () => {
  const request = { raw: "GET / HTTP/1.1\nHost: www.example.com\n\n", scheme: "https", host: "www.example.com" };
  const f = fixture([{ id: "1", label: "", request, target: null, extractions: [] }], [request.raw]);
  const [step] = f.state.editingSequence.steps, [card] = f.cards, server = card.parts[".step-server"];
  const hidden = () => [card.parts[".step-target"].hidden, card.parts["[data-set-target]"].hidden];
  const type = (value, ...options) => { server.value = value; f.context.syncSequenceStepFromDom(...options); };
  f.context.renderSequenceStepNotes();
  assert.deepEqual(hidden(), [true, false]);
  // Asked for, it says where the step goes now, and that alone pins nothing.
  card._asksServer = true;
  f.context.syncSequenceStepFromDom();
  assert.deepEqual([hidden(), server.value, step.target], [[false, true], "https://www.example.com", null]);
  type("127.0.0.1:8443");
  assert.deepEqual({ ...step.target }, { scheme: "https", host: "127.0.0.1", port: "8443" });
  assert.deepEqual([server.value, step.request.host], ["https://127.0.0.1:8443", "www.example.com"]);
  type("http://[::1]:8080/");
  assert.deepEqual({ ...step.target }, { scheme: "http", host: "::1", port: "8080" });
  // One that cannot be is kept as typed and stops a run, not a draft.
  type("http://example.com/path", { allowInvalidRequests: true });
  assert.deepEqual([server.value, server.attributes["aria-invalid"], step.target.host], ["http://example.com/path", "true", "::1"]);
  assert.throws(() => f.context.syncSequenceStepFromDom(), /Step 1 server: Target host must not include path/);
  assert.equal(server.focused, true);
  type("");
  assert.deepEqual([step.target, server.value, server.attributes["aria-invalid"]], [null, "https://www.example.com", "false"]);
});

test("a step names the variables that no earlier step sets", () => {
  const token = { variable_name: "token", source: "response_body", pattern: "t=(.+)" };
  const f = fixture([
    { id: "1", request: {}, extractions: [token] },
    { id: "2", request: {}, extractions: [] },
    { id: "3", request: {}, extractions: [] },
  ], ["GET /{{token}} HTTP/1.1", "GET /?a={{tokn}}&b={{ id }}&c={{tokn}} HTTP/1.1", "GET /{{ token }}?q={{7*7}} HTTP/1.1"]);
  f.context.renderSequenceStepNotes();
  assert.equal(f.cards[0].parts[".step-unset"].textContent, "No earlier step sets {{token}}");
  assert.equal(f.cards[1].parts[".step-unset"].textContent, "No earlier step sets {{tokn}}, {{id}}");
  assert.equal(f.cards[2].parts[".step-unset"].hidden, true);
});

test("deleting a sequence that has steps asks first", async () => {
  const deleted = [], asked = [];
  const { askToDeleteSequence } = loadFunctions(["askToDeleteSequence", "sequenceDisplayName"], {
    state: { sequenceDefinitions: [{ id: "a", name: "Login", steps: [{}, {}] }, { id: "b", name: "New", steps: [] }] },
    deleteSequence: async (id) => { deleted.push(id); }, handleSequenceActionError() {},
    showConfirmDialog: (message, onConfirm) => asked.push([message, onConfirm]),
  });
  await askToDeleteSequence("a");
  assert.deepEqual(deleted, []);
  assert.match(asked[0][0], /Login/);
  await asked[0][1]();
  await askToDeleteSequence("b");
  assert.deepEqual(deleted, ["a", "b"]);
  assert.equal(asked.length, 1, "an empty sequence goes at once");
});

test("steps that are not saved yet count too", async () => {
  const deleted = [], asked = [];
  const { askToDeleteSequence } = loadFunctions(["askToDeleteSequence", "sequenceDisplayName"], {
    state: { sequenceDefinitions: [{ id: "a", name: "New", steps: [] }], editingSequence: { id: "a", name: "Login", steps: [{}] } },
    deleteSequence: async (id) => { deleted.push(id); }, handleSequenceActionError() {},
    showConfirmDialog: (message) => asked.push(message),
  });
  await askToDeleteSequence("a");
  assert.deepEqual(deleted, []);
  assert.deepEqual(asked, ['Delete "Login" and its 1 step?']);
});

// A step of an HTTP server went out over HTTPS, and nothing on the screen said so.
test("a step written by hand shows its scheme, and goes by the one that is chosen", () => {
  const raw = "GET / HTTP/1.1\nHost: example.com:8080\n\n";
  const f = fixture([{ id: "1", label: "", request: { raw, scheme: "https", host: "example.com:8080" }, target: null, extractions: [] }], [raw]);
  const [step] = f.state.editingSequence.steps, scheme = f.cards[0].parts[".step-scheme"];
  f.context.renderSequenceStepNotes();
  assert.equal(scheme.value, "https");
  scheme.value = "http";
  f.context.syncSequenceStepFromDom();
  assert.deepEqual([step.request.scheme, step.target, scheme.value], ["http", null, "http"]);
  step.target = { scheme: "http", host: "other.example.com", port: "80" };
  f.context.renderSequenceStepNotes();
  scheme.value = "https";
  f.context.syncSequenceStepFromDom();
  assert.deepEqual({ ...step.target }, { scheme: "https", host: "other.example.com", port: "443" });
  assert.equal(f.cards[0].parts[".step-server"].value, "https://other.example.com");
});
