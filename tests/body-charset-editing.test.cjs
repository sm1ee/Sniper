// A text in the charset that its message declares is edited as that text and
// goes out in that charset. Production functions; synthetic messages only.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const { editorFixture, source, CM } = require("./replay-editor-fixture.cjs");
const workflow = require("../web/fuzzer-workflow.js");

const latin1 = (bytes) => Buffer.from(bytes).toString("latin1");
const base64 = (bytes) => Buffer.from(bytes, "latin1").toString("base64");
const sent = (body) => Buffer.from(body, "base64").toString("latin1");
const NAME = latin1([0xc0, 0xcc, 0xb8, 0xa7]); // 이름 in EUC-KR
const HANGUL = latin1([0xc7, 0xd1, 0xb1, 0xdb]); // 한글
const FORM = `name=${NAME}&v=1`;
const EUC_KR = "text/plain; charset=euc-kr";

function message(body, type = EUC_KR, more = {}) {
  return { scheme: "https", host: "example.com", method: "POST", path: "/a", preview_truncated: false,
    headers: [{ name: "Host", value: "example.com" }, { name: "Content-Type", value: type }],
    body: base64(body), body_encoding: "base64", ...more };
}
const head = (type = EUC_KR) => `POST /a HTTP/1.1\nHost: example.com\nContent-Type: ${type}\n\n`;

const toasts = [];
const c = loadFunctions(["buildEditableRawRequest", "parseEditableRawRequest", "buildEditableRawResponse", "parseEditableRawResponse",
  "interceptForwardPayload", "interceptDraftForReplay", "rawRequestWithBase64Body", "splitRawHttpMessage", "parseReplayHttpVersionToken", "normalizeReplayHttpVersion", "headerValue", "normalizedHeaders",
  "headerNameEquals", "editableRequestBodyLength", "editableResponseBodyLength", "decodedBase64Length", "utf8ByteLength", "validateRawHttpBodyFraming",
  "responseMustNotIncludeBody", "responseStatusMustNotIncludeBody", "responseContentLengthMayDescribeRepresentation"], {
  atob, btoa, TextEncoder, TextDecoder, URL, httpRequestAuthoritiesEquivalent: () => true,
  mergeHeaders: (headers) => headers,
  document: { getElementById: () => ({ checked: true }) }, showToast: (text) => toasts.push(text),
});
const forward = (held, text) => c.interceptForwardPayload("request", { request: held }, { text, bytes: true, edited: true }).request;

test("Intercept shows a held body in its own charset and sends what is typed in it", () => {
  const held = message(FORM);
  held.headers.push({ name: "Content-Length", value: String(FORM.length) });
  const shown = c.buildEditableRawRequest(held, true, { bytes: true });
  assert.ok(shown.endsWith("\n\nname=이름&v=1"), shown);
  assert.equal(forward(held, shown).body, held.body, "unedited, byte for byte");
  const request = forward(held, `${shown}&add=한글`);
  assert.equal(sent(request.body), `${FORM}&add=${HANGUL}`);
  assert.equal(request.body_encoding, "base64");
  assert.equal(c.headerValue(request.headers, "content-length"), String(FORM.length + 9), "the bytes that go out");
});

test("a held response is edited in the charset that it or its page names", () => {
  for (const [type, start] of [["text/html; charset=EUC-KR", "<p>"], ["text/html", "<meta charset=euc-kr><p>"]]) {
    const held = { status: 200, headers: [{ name: "Content-Type", value: type }], body: base64(start + NAME), body_encoding: "base64" };
    const shown = c.buildEditableRawResponse(held, { bytes: true });
    assert.ok(shown.endsWith(`${start}이름`), shown);
    const payload = (text) => c.interceptForwardPayload("response", { response: held, method: "GET" }, { text, bytes: true, edited: true });
    assert.equal(payload(shown).response.body, held.body);
    assert.equal(sent(payload(shown.replace("이름", "한글")).response.body), start + HANGUL);
  }
});

test("a body is read back as it was shown, whatever becomes of its Content-Type", () => {
  const korean = message(FORM), shown = c.buildEditableRawRequest(korean, true, { bytes: true });
  assert.equal(sent(forward(korean, shown.replace("charset=euc-kr", "charset=utf-8").replace("v=1", "v=글")).body),
    `name=${NAME}&v=${HANGUL.slice(2)}`);
  const bytes = message(FORM, "text/plain"), raw = c.buildEditableRawRequest(bytes, true, { bytes: true });
  assert.ok(raw.endsWith(`\n\n${FORM}`), "one character per byte");
  assert.equal(sent(forward(bytes, raw.replace("text/plain", EUC_KR).replace("v=1", "v=2")).body), FORM.replace("v=1", "v=2"));
});

test("what is no text in the declared charset stays as bytes", () => {
  const cases = [
    [`${FORM}\xff`, EUC_KR], // not EUC-KR throughout
    ["a\0b\xc0\xcc", EUC_KR], // a NUL
    [FORM, "application/octet-stream; charset=euc-kr"],
    [FORM, "text/plain; charset=no-such-set"],
    [FORM, "text/plain; charset=utf-8"],
    ["\x81\x30\x81\x30", "text/plain; charset=gb18030"], // four bytes a character
  ];
  for (const [body, type] of cases) {
    const held = message(body, type), shown = c.buildEditableRawRequest(held, true, { bytes: true });
    assert.equal(shown.slice(shown.indexOf("\n\n") + 2), body, `${type}: ${JSON.stringify(body)}`);
    assert.equal(sent(forward(held, `${shown}!`).body), `${body}!`);
  }
  const packed = message("\x8b\xe9", "text/plain; charset=iso-8859-1");
  packed.headers.push({ name: "Content-Encoding", value: "br" });
  assert.ok(c.buildEditableRawRequest(packed, true, { bytes: true }).endsWith("\n\n\x8b\xe9"), "still compressed");
});

test("two sequences for one character: the body keeps the one it uses", () => {
  // Both read as 纊 in Shift_JIS.
  for (const wide of ["\xed\x40", "\xfa\x5c"]) {
    const held = message(`a${wide}`, "text/plain; charset=shift_jis"), shown = c.buildEditableRawRequest(held, true, { bytes: true });
    assert.ok(shown.endsWith("a纊"), shown);
    assert.equal(sent(forward(held, `${shown}日`).body), `a${wide}\x93\xfa`);
  }
  const both = message("\xed\x40\xfa\x5c", "text/plain; charset=shift_jis");
  assert.ok(c.buildEditableRawRequest(both, true, { bytes: true }).endsWith("\n\n\xed\x40\xfa\x5c"), "it cannot keep both");
});

test("a character that the charset has not goes as UTF-8, and a toast names it", () => {
  toasts.length = 0;
  const held = message(FORM), shown = c.buildEditableRawRequest(held, true, { bytes: true });
  assert.equal(sent(forward(held, `${shown}é😀한😀`).body), `${FORM}${Buffer.from("é😀").toString("latin1")}${HANGUL.slice(0, 2)}${Buffer.from("😀").toString("latin1")}`);
  assert.deepEqual(toasts, ["EUC-KR has no é 😀. It goes out as UTF-8."]);
});

test("plain ASCII takes the charset with the first character beyond it", () => {
  const plain = message("", EUC_KR, { body: "name=a", body_encoding: "utf8" });
  const shown = c.buildEditableRawRequest(plain, true, { bytes: true });
  assert.deepEqual([forward(plain, `${shown}b`).body, forward(plain, `${shown}b`).body_encoding], ["name=ab", "utf8"]);
  assert.equal(sent(forward(plain, `${shown}한글`).body), `name=a${HANGUL}`);
  // The type that goes out with it, not the one that came.
  assert.equal(forward(plain, `${shown}한글`.replace("euc-kr", "utf-8")).body, "name=a한글");
  const wide = message("", "text/plain; charset=utf-16le", { body: "name=a", body_encoding: "utf8" });
  assert.equal(forward(wide, `${head("text/plain; charset=utf-16le")}name=a한`).body, "name=a한", "these bytes are no UTF-16");
  const response = { status: 200, headers: [{ name: "Content-Type", value: EUC_KR }], body: "ok", body_encoding: "utf8" };
  const edited = c.interceptForwardPayload("response", { response, method: "GET" }, { text: `HTTP/1.1 200\nContent-Type: ${EUC_KR}\n\n한글`, bytes: true, edited: true });
  assert.equal(sent(edited.response.body), HANGUL);
});

test("an edited held request opens in Replay as the bytes it stands for", () => {
  for (const held of [message(FORM), message("", EUC_KR, { body: "v=1", body_encoding: "utf8" })]) {
    const text = `${c.buildEditableRawRequest(held, true, { bytes: true })}한글`;
    const { request, requestText } = c.interceptDraftForReplay({ text, bytes: true }, held);
    assert.ok(sent(request.body).endsWith(`v=1${HANGUL}`));
    assert.equal(requestText, head() + request.body);
  }
});

function replay(body, type = EUC_KR, encoding = "base64") {
  const f = editorFixture();
  f.context.showToast = (text) => toasts.push(text);
  const get = f.document.getElementById;
  f.document.getElementById = (id) => id === "proxySettingAutoContentLength" ? { checked: true } : get(id);
  f.a.baseRequest = message(body, type, encoding === "base64" ? {} : { body, body_encoding: encoding });
  f.a.requestText = head(type) + f.a.baseRequest.body;
  f.render();
  f.type = (text, at = f.cv().getContent().length) => f.edit(at, at, text);
  f.replace = (from, to) => { const at = f.cv().getContent().indexOf(from); f.edit(at, at + from.length, to); };
  f.body = () => f.context.parseEditableRawRequest(f.a.requestText, f.a.baseRequest);
  return f;
}

test("Replay keeps the charset over edits, undo, tabs and a sent draft", () => {
  const f = replay(FORM), original = f.a.requestText;
  assert.ok(f.cv().getText().endsWith("name=이름&v=1"));
  f.type("한글");
  assert.equal(sent(f.body().body), `${FORM}${HANGUL}`);
  assert.ok(f.cv().getText().endsWith("v=1한글"), "as typed");
  assert.equal(f.undo(), true);
  assert.equal(f.a.requestText, original);
  assert.equal(f.redo(), true);
  f.switchTo(f.b); f.switchTo(f.a);
  assert.ok(f.cv().getText().endsWith("name=이름&v=1한글"));
  // A send makes the request that went out the base, with the type it has now.
  f.replace("; charset=euc-kr", "");
  f.a.baseRequest = f.context.cloneEditableRequest(f.body());
  f.render();
  f.type("글");
  assert.equal(sent(f.body().body), `${FORM}${HANGUL}${HANGUL.slice(2)}`);
  f.context.state.replayMessageViews.request = "hex";
  f.context.renderReplayViewContent("request");
  assert.match(f.cv().getContent(), /c0 cc b8 a7/, "Hex shows the bytes");
});

test("a body that Replay opened as bytes stays bytes under another Content-Type", () => {
  const f = replay(FORM, "text/plain");
  f.replace("text/plain", EUC_KR);
  f.a.baseRequest = f.context.cloneEditableRequest(f.body());
  f.render();
  assert.ok(f.cv().getText().endsWith(FORM));
  f.type("!");
  assert.equal(sent(f.body().body), `${FORM}!`);
});

test("what the charset has not is shown again as it was typed", () => {
  toasts.length = 0;
  const f = replay(FORM);
  f.type("😀"); f.type("1"); f.type("\u4f60"); f.type("&"); // 你, whose UTF-8 ends in half a pair
  const draft = f.a.requestText;
  assert.equal(sent(f.body().body), `${FORM}${Buffer.from("😀1你&").toString("latin1")}`);
  assert.equal(new Set(toasts).size, toasts.length, "each is named once");
  f.switchTo(f.b); f.switchTo(f.a);
  assert.ok(f.cv().getText().includes("이름&v=1😀1"), f.cv().getText());
  f.type("한글");
  assert.equal(sent(f.body().body), `${sent(draft.slice(head().length))}${HANGUL}`, "every byte is still there");
});

test("plain ASCII in Replay takes the charset with the first character beyond it", () => {
  const f = replay("name=a", EUC_KR, "utf8");
  f.type("b");
  assert.equal(f.a.requestText, `${head()}name=ab`, "still text");
  f.type("한글");
  assert.equal(sent(f.body().body), `name=ab${HANGUL}`);
  assert.ok(f.cv().getText().endsWith("name=ab한글"));
  assert.equal(f.undo(), true);
  assert.equal(sent(f.body().body), "name=a", "the typing is one step");
  const utf8 = replay("name=한", EUC_KR, "utf8");
  utf8.type("글");
  assert.equal(utf8.a.requestText, `${head()}name=한글`, "it is UTF-8 already, whatever its type says");
});

function fuzzer(body, type = EUC_KR, encoding = "base64") {
  const f = editorFixture();
  const OriginalView = f.context.CM.EditorView;
  f.context.CM.EditorView = class extends OriginalView {
    constructor(options) { super(options); this.contentDOM.setAttribute = () => {}; }
  };
  Object.assign(f.els, { fuzzerRequestCM: {}, fuzzerPayloadsEditor: { value: "" }, fuzzerMeta: {} });
  Object.assign(f.context, {
    SniperFuzzerWorkflow: workflow, showToast: (text) => toasts.push(text),
    renderFuzzerResultsWorkflow() {}, renderFuzzerSetup() {}, renderEmptyFuzzerResults() {},
    renderFuzzerPayloadsEditor() {}, wireFuzzerMarkerSelection() {}, scheduleFuzzerSetupRender() {},
    scheduleWorkspaceStateSave() {}, fuzzerSetupNode: () => null,
  });
  for (const name of ["renderFuzzer", "updateFuzzerRequestText", "followFuzzerRequestEdit", "urlTargetOfEdit", "requestUrlTarget",
    "markFuzzerDraftChanged", "keepFuzzerBase", "fuzzerDraftForEdit", "fuzzerBodyIsBinary", "fuzzerShownText", "fuzzerStoredText", "fuzzerDraftShowsBytes", "fuzzerMarkerDraft",
    "fuzzerRequestTextForAction", "parseFuzzerRequestTemplate", "fuzzerDraftBase", "replayDraftBase", "namesARequestHost", "joinAuthority", "fuzzerRawOffsetForEditorOffset", "markFuzzerPosition", "fuzzerBaseRequestFor"]) {
    vm.runInContext(source(name), f.context);
  }
  f.state.fuzzerBaseRequest = message(body, type, encoding === "base64" ? {} : { body, body_encoding: encoding });
  f.state.fuzzerRequestText = head(type) + f.state.fuzzerBaseRequest.body;
  f.state.fuzzerPayloadsText = "";
  f.cv = () => f.context.getCMView("fuzzerReq");
  f.render = () => f.context.renderFuzzer();
  f.render();
  f.type = (text, at = f.cv().getContent().length) => f.edit(at, at, text);
  f.template = () => f.context.parseFuzzerRequestTemplate(f.state.fuzzerRequestText);
  return f;
}

test("a Fuzzer template is edited in the charset, its positions around whole characters", () => {
  const section = "\xa1\xd7"; // § itself in EUC-KR, which is no position
  const f = fuzzer(`name=${NAME}&s=${section}&v=1`);
  assert.equal(f.cv().getText(), `${head()}name=이름&s=${workflow.BYTE_A7}&v=1`);
  f.type("한글");
  assert.equal(sent(f.template().body), `name=${NAME}&s=${section}&v=1${HANGUL}`);
  const at = f.cv().getContent().indexOf("이름");
  f.context.markFuzzerPosition(at, at + 2);
  assert.equal(f.state.fuzzerRequestText, `${head()}${base64("name=")}§${base64(NAME)}§${base64(`&s=${section}&v=1${HANGUL}`)}`);
  const checked = workflow.preflight(f.template(), ["이"], { attackType: "sniper" });
  assert.equal(sent(checked.samples[0].request.body), `name=${Buffer.from("이").toString("latin1")}&s=${section}&v=1${HANGUL}`,
    "a payload goes in as UTF-8");
  f.render();
  assert.ok(f.cv().getText().includes("name=§이름§&s="));
});

test("a started Fuzzer run leaves the way its body is read", () => {
  const f = fuzzer(FORM, "text/plain");
  const at = f.cv().getContent().indexOf("text/plain");
  f.edit(at, at + 10, EUC_KR);
  f.context.keepFuzzerBase(f.template());
  f.type("!");
  assert.equal(sent(f.template().body), `${FORM}!`);
});

test("plain ASCII in the Fuzzer takes the charset, and a position alone does not", () => {
  const f = fuzzer("name=a&v=1", EUC_KR, "utf8");
  f.type("§x§");
  assert.equal(f.state.fuzzerRequestText, `${head()}name=a&v=1§x§`);
  f.type("한글");
  assert.equal(f.state.fuzzerRequestText, `${head()}${base64("name=a&v=1")}§${base64("x")}§${base64(HANGUL)}`);
});

function sequence(request) {
  const field = { value: "", setAttribute() {} };
  const card = { querySelector: (selector) => (selector === ".step-request-text" ? field : null), querySelectorAll: () => [] };
  const step = { id: "1", label: "", request, extractions: [] };
  const context = loadFunctions(["syncSequenceStepFromDom", "buildEditableRawRequest", "parseEditableRawRequest", "splitRawHttpMessage",
    "parseReplayHttpVersionToken", "normalizeReplayHttpVersion", "headerValue", "normalizedHeaders", "headerNameEquals", "editableRequestBodyLength", "decodedBase64Length",
    "utf8ByteLength", "validateRawHttpBodyFraming"], {
    atob, btoa, TextEncoder, TextDecoder, URL, state: { editingSequence: { id: "s", steps: [step] } }, showToast: (text) => toasts.push(text),
    document: { getElementById: (id) => (id === "proxySettingAutoContentLength" ? { checked: true } : { querySelectorAll: () => [card] }) },
    replayHttpVersionFromText: () => "", sequenceRequestErrorMessage: (_step, _index, error) => error, httpRequestAuthoritiesEquivalent: () => true,
  });
  field.value = context.sequenceShownText(step, context.buildEditableRawRequest(request)).replace(/\r\n?/g, "\n");
  return { step, field, sync: () => context.syncSequenceStepFromDom() };
}

test("a Sequence step is edited in the charset and stays Base64 where it is none", () => {
  const body = `a=${NAME}\r\nb=1`;
  const f = sequence(message(body));
  assert.ok(f.field.value.endsWith("a=이름\nb=1"), f.field.value);
  f.sync();
  assert.equal(sent(f.step.request.body), body, "with the line ending that the field dropped");
  f.field.value += "한글";
  f.sync();
  f.field.value = f.field.value.replace("charset=euc-kr", "charset=x");
  f.sync();
  assert.equal(sent(f.step.request.body), `${body}${HANGUL}`);
  assert.equal(f.step.request_text, `${head("text/plain; charset=x")}${f.step.request.body}`);
  f.field.value += "글";
  f.sync();
  assert.equal(sent(f.step.request.body), `${body}${HANGUL}${HANGUL.slice(2)}`, "the changed type does not count");

  const file = sequence(message("\x89PNG", "image/png"));
  assert.ok(file.field.value.endsWith(base64("\x89PNG")));
  const plain = sequence(message("", EUC_KR, { body: "v=1", body_encoding: "utf8" }));
  plain.field.value += "한글";
  plain.sync();
  assert.equal(sent(plain.step.request.body), `v=1${HANGUL}`);
  assert.ok(plain.step.request_text.endsWith(plain.step.request.body));
});
