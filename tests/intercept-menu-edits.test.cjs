// The Intercept menu and Cmd+R act on the request as the editor shows it. The
// server knows an edit only once it is forwarded, so Send to Replay and Copy as
// gave the request as it came in. Synthetic records; nothing is sent.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const tick = () => new Promise(setImmediate);

const held = (body, encoding = "utf8", type = "application/json") => ({ id: "held-a", peer_addr: "127.0.0.1:1", request: {
  scheme: "https", host: "example.com", method: "POST", path: "/pay",
  headers: [{ name: "Host", value: "example.com" }, { name: "Content-Type", value: type }, { name: "Content-Length", value: "8" }],
  body, body_encoding: encoding, preview_truncated: false } });

function fixture(record, { codeMirror = true } = {}) {
  const f = { tabs: [], copied: [], toasts: [], text: "" };
  const state = { activeSession: { id: "session-a" }, replayTabs: [], selectedInterceptId: "held-a", selectedInterceptRecord: record, interceptEditorSeedId: "held-a" };
  const editor = { get value() { return f.text; } };
  f.c = loadFunctions(["runInterceptMenuAction", "loadInterceptForMenu", "interceptRecordAsTransactionShape", "cloneEditableRequest",
    "buildEditableRawRequest", "parseEditableRawRequest", "normalizedHeaders", "headerNameEquals", "headerValue", "splitRawHttpMessage",
    "parseReplayHttpVersionToken", "normalizeReplayHttpVersion", "editableRequestBodyLength", "decodedBase64Length", "validateRawHttpBodyFraming",
    "rawRequestWithBase64Body"], {
    state, els: { interceptRequestEditor: editor }, URL, TextEncoder, atob, btoa,
    document: { getElementById: () => ({ checked: true }) }, currentSessionId: () => "session-a", sessionQueryPath: path => path,
    getCMView: key => codeMirror && key === "interceptReq" ? { getText: () => f.text, preservesLineEndings: true } : null,
    fetch: async path => { assert.equal(path, "/api/intercepts/held-a"); return { ok: true, json: async () => structuredClone(record) }; },
    requireOkResponse: async () => {}, createReplayTab: seed => { f.tabs.push(seed); return { id: "tab", ...seed }; },
    setActiveTool() {}, scheduleWorkspaceStateSave() {}, renderToolPanels() {}, showToast: message => f.toasts.push(message),
    transactionUrlFromSource: ({ scheme, host, path }) => `${scheme}://${host}${path}`,
    recordToFormat: shape => JSON.stringify([shape.method, shape.path, shape.request.body_preview, shape.request.body_encoding]),
    copyTextToClipboard: async text => { f.copied.push(text); },
    handleClipboardActionError: error => f.toasts.push(error.message),
  });
  f.text = f.c.buildEditableRawRequest(record.request, true, { bytes: codeMirror });
  f.run = async action => { f.c.runInterceptMenuAction(action, "held-a", () => true); await tick(); };
  return f;
}

for (const codeMirror of [true, false]) test(`the menu takes an edited request from the ${codeMirror ? "" : "plain "}editor`, async () => {
  const f = fixture(held('{"n":10}'), { codeMirror });
  f.text = f.text.replace("POST /pay", "PUT /refund").replace("Host: example.com", "Host:  api.example.com").replace('{"n":10}', '{"n":12345}');
  await f.run("send-to-replay");
  const [{ baseRequest, requestText, sourceTransactionId }] = f.tabs;
  // As typed, with the length that Forward would write.
  assert.equal(requestText, f.text.replace("Content-Length: 8", "Content-Length: 11"));
  assert.deepEqual([baseRequest.method, baseRequest.path, baseRequest.host, baseRequest.body], ["PUT", "/refund", "api.example.com", '{"n":12345}']);
  assert.equal(sourceTransactionId, null);
  await f.run("copy-as-curl"); await f.run("copy-url");
  assert.deepEqual(f.copied, ['["PUT","/refund","{\\"n\\":12345}","utf8"]', "https://api.example.com/refund"]);
});

test("an edited binary body reaches Replay as the Base64 its draft keeps", async () => {
  const f = fixture(held(btoa("\x00\x01\xff"), "base64", "application/octet-stream"));
  assert.ok(f.text.endsWith("\n\n\x00\x01\xff"));
  f.text += "\x02";
  await f.run("send-to-replay");
  assert.equal(f.tabs[0].baseRequest.body, btoa("\x00\x01\xff\x02"));
  assert.ok(f.tabs[0].requestText.endsWith(`Content-Length: 4\n\n${btoa("\x00\x01\xff\x02")}`), f.tabs[0].requestText);
});

test("without an edit of this request, the menu gives it as it was held", async () => {
  const f = fixture(held('{"n":10}'));
  const untouched = f.text;
  await f.run("send-to-replay");
  f.text = "PUT /other HTTP/1.1\nHost: example.com"; f.c.state.interceptEditorSeedId = "held-b";
  await f.run("send-to-replay");
  f.c.state.interceptEditorSeedId = "held-a"; f.c.state.selectedInterceptRecord = { id: "held-b" };
  await f.run("send-to-replay");
  assert.deepEqual(f.tabs.map(tab => [tab.requestText, tab.baseRequest.path]), Array(3).fill([untouched, "/pay"]));
});

// Forward keeps it there too, unless Host is what was edited.
test("an edit that leaves Host alone keeps the place the held request goes to", async () => {
  const record = held('{"n":10}'); record.request.host = "192.0.2.10:8443";
  const f = fixture(record), text = f.text;
  f.text = text.replace("POST /pay", "PUT /refund");
  await f.run("send-to-replay"); await f.run("copy-url");
  assert.deepEqual([f.tabs[0].baseRequest.host, f.copied[0]], ["192.0.2.10:8443", "https://192.0.2.10:8443/refund"]);
  assert.match(f.tabs[0].requestText, /^Host: example\.com$/m);
  f.text = text.replace("Host: example.com", "Host: api.example.com");
  await f.run("send-to-replay");
  assert.equal(f.tabs[1].baseRequest.host, "api.example.com");
});

test("an edit that is not a request opens no tab and says why", async () => {
  const f = fixture(held("")); f.text = "not a request line at all";
  await f.run("send-to-replay");
  assert.equal(f.tabs.length, 0); assert.deepEqual(f.toasts, ["Invalid request line in editor"]);
});

test("Forward lets a request out as it is written, and an upgrade only as a client can send it", () => {
  const { c } = fixture(held('{"n":10}'));
  const { interceptForwardPayload } = loadFunctions(["interceptForwardPayload", "messageForEdit", "splitRawHttpMessage"], {
    parseEditableRawRequest: (...args) => c.parseEditableRawRequest(...args.slice(0, 3), { autoContentLength: false }),
    validateRawHttpBodyFraming: c.validateRawHttpBodyFraming, editableRequestBodyLength: c.editableRequestBodyLength,
  });
  const head = "POST /pay HTTP/1.1\r\nHost:example.com\r\n";
  for (const [framing, body] of [["Transfer-Encoding: chunked", "5\r\nhello\r\n0\r\n\r\n"], ["Content-Length: 3", "hello"], ["Content-Length: 5\r\nContent-Length: 3", "hello"]]) {
    const text = `${head}${framing}\r\n\r\n${body}`;
    const forward = upgrade => interceptForwardPayload("request", { ...held(""), is_websocket: upgrade }, { text, bytes: true, edited: true });
    const { request, unspaced } = forward(false);
    assert.equal(request.body, body);
    assert.deepEqual([...unspaced], [0], "Host was typed without a space after the colon");
    assert.equal(request.headers.slice(1).map(({ name, value }) => `${name}: ${value}`).join("\r\n"), framing);
    assert.throws(() => forward(true), /Transfer-Encoding|Content-Length/);
  }
});

// The queue of requests had a menu, that of responses had none.
test("the menu of a held response copies its URL and the response as the editor shows it", async () => {
  const response = { id: "held-r", scheme: "https", host: "example.com", method: "GET", path: "/cart", status: 200, response: {
    status: 200, headers: [{ name: "Content-Type", value: "text/plain" }, { name: "Content-Length", value: "3" }], body: "two", body_encoding: "utf8" } };
  const f = { copied: [], toasts: [], text: "", chosen: [] };
  const state = { activeSession: { id: "session-a" }, responseIntercepts: [response], selectedResponseInterceptId: "held-r",
    selectedResponseInterceptRecord: response, responseInterceptEditorSeedId: "held-r" };
  const c = loadFunctions(["showResponseInterceptMenu", "copyHeldResponse", "loadInterceptForMenu", "copyMessageContentForRecord", "readableMessage",
    "buildRawResponse", "buildRawResponseHead", "buildEditableRawResponse", "parseEditableRawResponse", "interceptDraft", "interceptForwardPayload",
    "normalizedHeaders", "headerNameEquals", "splitRawHttpMessage", "editableResponseBodyLength", "decodedBase64Length", "responseMustNotIncludeBody", "responseStatusMustNotIncludeBody",
    "responseContentLengthMayDescribeRepresentation", "validateRawHttpBodyFraming", "createRecordClipboardOwner", "copyMenuTargetUrl",
    "transactionUrlFromSource", "forwardSelectedResponseIntercept"], {
    state, els: {}, URL, TextEncoder, TextDecoder, atob, btoa, document: { getElementById: () => ({ checked: true }) },
    currentSessionId: () => "session-a", sessionQueryPath: path => path, getHistoryItem: () => null,
    getCMView: key => key === "interceptRes" ? { getText: () => f.text, preservesLineEndings: true } : null,
    fetch: async path => { assert.equal(path, "/api/response-intercepts/held-r"); return { ok: true, json: async () => structuredClone(response) }; },
    requireOkResponse: async () => {}, showToast: message => f.toasts.push(message), copyTextToClipboard: async text => { f.copied.push(text); },
    buildUrlFromTarget: (scheme, host, _port, path) => `${scheme}://${host}${path}`,
    handleClipboardActionError: error => f.toasts.push(error.message),
    selectInterceptQueueItem: async (queue, id) => { f.chosen.push([queue, id]); },
    renderBody: message => message.body_preview, openReplayStripMenu: (event, items) => { f.menu = new Map(items); },
  });
  // The document closes a menu at every contextmenu that reaches it.
  const open = (id = "held-r") => {
    let stopped = false;
    c.showResponseInterceptMenu({ preventDefault() {}, stopPropagation() { stopped = true; } }, id);
    assert.equal(stopped, true);
  };
  const run = async label => { f.copied.length = 0; f.menu.get(label)(); await tick(); await tick(); return f.copied[0]; };
  f.text = c.buildEditableRawResponse(response.response, { bytes: true });
  open();
  assert.deepEqual([...f.menu.keys()], ["Copy URL", "Copy response headers", "Copy response body", "Copy response raw"]);
  assert.deepEqual(f.chosen, []);
  assert.equal(await run("Copy URL"), "https://example.com/cart");
  assert.equal(await run("Copy response headers"), "HTTP/1.1 200\r\nContent-Type: text/plain\r\nContent-Length: 3\r\n");
  assert.equal(await run("Copy response body"), "two");
  // Edited here, and not forwarded yet.
  f.text = f.text.replace("200", "404").replace("two", "three");
  assert.equal(await run("Copy response body"), "three");
  assert.match(await run("Copy response raw"), /^HTTP\/1\.1 404\r?\n[^]*Content-Length: 5\r?\n\r?\nthree$/);
  // The words beside the status, the server's and those that are typed.
  const forwarded = text => c.interceptForwardPayload("response", response, { text, bytes: true, edited: true }).response;
  assert.equal(forwarded(f.text).reason, undefined, "the usual ones, which the editor does not show");
  response.response.reason = "Very Fine";
  f.text = c.buildEditableRawResponse(response.response, { bytes: true });
  assert.match(f.text, /^HTTP\/1\.1 200 Very Fine\r\n/);
  assert.match(await run("Copy response raw"), /^HTTP\/1\.1 200 Very Fine\n/);
  assert.equal(forwarded(f.text).reason, "Very Fine");
  const made = forwarded(f.text.replace("200 Very Fine", "201 Made"));
  assert.deepEqual([made.status, made.reason], [201, "Made"]);
  assert.equal(forwarded(f.text.replace(" Very Fine", "")).reason, "", "taken out");
  // Its type is what says that these bytes are a text.
  response.response = { status: 200, headers: [{ name: "Content-Type", value: "text/plain; charset=euc-kr" }], body: "x9Gx2w==", body_encoding: "base64" };
  state.selectedResponseInterceptRecord = null;
  assert.equal(await run("Copy response body"), "\ud55c\uae00", f.toasts.join());
  state.selectedResponseInterceptId = "held-b";
  open();
  assert.deepEqual(f.chosen, [["response", "held-r"]]);
});
