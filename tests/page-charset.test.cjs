// A page in another charset, or with one bad byte, is kept as bytes. It is text
// all the same, and it is read as such in every view.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const toasts = [];
const copied = [];
const c = loadFunctions([
  "renderBody", "readableMessage", "prettyFormat", "prettyMarkup", "markupTagEnd", "prettyJsonText", "responseRenderModel", "copyResponseContentForRecord",
  "binaryBodyPlaceholder", "safeDecodeBase64", "base64ToBytes", "formatSize", "buildRawResponse", "buildRawResponseHead",
  "normalizedHeaders", "headerNameEquals",
], {
  atob, TextDecoder, Uint8Array,
  copyTextToClipboard: async (text) => { copied.push(text); },
  showToast: (...args) => toasts.push(args[0]),
});
const page = (content_type, bytes, more = {}) => ({
  content_type, body_encoding: "base64", body_preview: Buffer.from(bytes).toString("base64"), body_size: bytes.length, headers: [], ...more,
});
const KOREAN = [0xc7, 0xd1, 0xb1, 0xdb]; // 한글 in EUC-KR
const ascii = (text) => [...Buffer.from(text)];

test("a page is read by the charset its type names", () => {
  assert.equal(c.renderBody(page("text/html; charset=euc-kr", KOREAN)), "한글");
  assert.equal(c.renderBody(page('text/plain; charset="Shift_JIS"', [0x93, 0xfa, 0x96, 0x7b])), "日本");
  assert.equal(c.renderBody(page("application/json; charset=iso-8859-1", ascii('{"a":"').concat(0xe9, ascii('"}')))), '{"a":"é"}');
});

test("or by the charset the page names itself, or else as UTF-8 with the bad byte marked", () => {
  const meta = ascii('<meta charset="euc-kr"><p>').concat(KOREAN);
  assert.equal(c.renderBody(page("text/html", meta)), '<meta charset="euc-kr"><p>한글');
  assert.equal(c.renderBody(page("text/html; charset=no-such-set", ascii("한").concat(0xff))), "한\ufffd");
  const cut = page("text/html; charset=utf-8", [0xff].concat(ascii("한").slice(0, 2)), { preview_truncated: true });
  assert.equal(c.renderBody(cut), "\ufffd\n\n[preview truncated]", "a character cut in two is not a bad one");
});

test("Render and Pretty take such a page as they take any other", () => {
  const html = page("text/html; charset=euc-kr", ascii("<div><p>").concat(KOREAN, ascii("</p></div>")));
  assert.deepEqual({ ...c.responseRenderModel(html) }, { html: "<div><p>한글</p></div>", truncated: false });
  const text = c.prettyFormat(`HTTP/1.1 200\n\n${c.renderBody(html)}`, html);
  assert.ok(text.split("\n").length > 4, text);
});

test("what is no text stays bytes", () => {
  assert.equal(c.renderBody(page("application/pdf", [0x25, 0xe9])), "%é");
  assert.equal(c.renderBody(page("application/grpc-web-text+json", [0x25, 0xe9])), "%é");
  assert.equal(c.renderBody(page("text/plain", [0x61, 0x00, 0xe9])), "a\0é", "a zero byte is no text");
  assert.equal(c.renderBody(page("text/plain; charset=utf-16le", [0x5c, 0xd5, 0x61, 0x00])), "한a");
});

test("copying a body gives its text, and a binary one is refused", async () => {
  await c.copyResponseContentForRecord({ status: 200, response: page("text/html; charset=euc-kr", KOREAN) }, "response-body");
  assert.deepEqual(copied.splice(0), ["한글"]);
  const pdf = { status: 200, response: page("application/pdf", [0x25, 0xe9]) };
  toasts.length = 0;
  await c.copyResponseContentForRecord(pdf, "response-body");
  await c.copyResponseContentForRecord(pdf, "response-raw");
  assert.deepEqual([copied.length, toasts], [0, ["Binary body cannot be copied as text", "Binary body cannot be copied as text"]]);
  await c.copyResponseContentForRecord(pdf, "response-headers");
  assert.equal(copied.length, 1);
});
