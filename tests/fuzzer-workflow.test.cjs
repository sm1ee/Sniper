// Synthetic draft fixtures only. No browser, proxy, server, or outbound requests.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const workflow = require("../web/fuzzer-workflow.js");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const request = (patch = {}) => ({
  scheme: "https", host: "example.com", method: "GET", path: "/items?q=$payload$",
  headers: [{ name: "Host", value: "example.com" }], body: "", body_encoding: "utf8", preview_truncated: false,
  ...patch,
});
const rawForm = (body = "q=one&q=two&empty=", newline = "\n") => [
  "POST /search?q=a%2Bb&q=x+y&empty=&flag&value=a=b HTTP/1.1", "Host: example.com",
  "Content-Type: application/x-www-form-urlencoded; charset=UTF-8", "", body,
].join(newline);

test("module exports the same pure browser and CommonJS API", () => {
  const source = fs.readFileSync(path.join(__dirname, "../web/fuzzer-workflow.js"), "utf8");
  const context = vm.createContext({ window: {}, TextEncoder });
  vm.runInContext(source, context);
  assert.deepEqual(Object.keys(context.window.SniperFuzzerWorkflow), Object.keys(workflow));
  assert.ok(Object.isFrozen(context.window.SniperFuzzerWorkflow));
  assert.equal(context.window.SniperFuzzerWorkflow.payloadText([""]), "\n");
});

test("local safety limits stay aligned with the backend Fuzzer constants", () => {
  const rust = fs.readFileSync(path.join(__dirname, "../src/fuzzer.rs"), "utf8");
  for (const [key, name] of [
    ["payloads", "MAX_FUZZER_PAYLOADS"], ["payloadBytes", "MAX_FUZZER_PAYLOAD_BYTES"],
    ["totalPayloadBytes", "MAX_FUZZER_TOTAL_PAYLOAD_BYTES"], ["markers", "MAX_FUZZER_MARKERS_PER_REQUEST"],
    ["expandedRequestBytes", "MAX_FUZZER_EXPANDED_REQUEST_BYTES"], ["requests", "MAX_FUZZER_REQUESTS"],
    ["concurrency", "MAX_FUZZER_CONCURRENCY"],
  ]) {
    const expression = rust.match(new RegExp(`const ${name}: usize = ([0-9_* ]+);`));
    assert.ok(expression, name);
    const value = expression[1].split("*").reduce((product, part) => product * Number(part.trim().replace(/_/g, "")), 1);
    assert.equal(workflow.limits[key], value, name);
  }
});

test("payload lines match the existing editor semantics exactly", () => {
  const legacy = loadFunctions(["splitFuzzerPayloadLines"]);
  for (const text of [undefined, null, "", "a", " ", "a\n", "\n", "\n\n", "a\n\n", " a \r\nb\r\r\n", "$1\n$&\n😀\n"]) {
    assert.deepEqual(workflow.payloadLines(text), Array.from(legacy.splitFuzzerPayloadLines(text)));
  }
});

test("editor serialization round-trips empty and trailing empty payloads without trimming or deduplication", () => {
  for (const payloads of [[], [""], ["", ""], ["a", ""], ["a", "", ""], [" a ", "😀", "a", "a"]]) {
    assert.deepEqual(workflow.payloadLines(workflow.payloadText(payloads)), payloads);
  }
  assert.throws(() => workflow.payloadText(["a\nb"]), /single-line/);
  assert.throws(() => workflow.payloadText(["a\rb"]), /single-line/);
  assert.throws(() => workflow.payloadText([1]), /single-line/);
});

test("payload validation uses UTF-8 bytes and Rust's single trailing-CR normalization", () => {
  assert.deepEqual(workflow.validatePayloads(["", " a ", "é", "😀", "x\r", "y\r\r"]), {
    valid: true, errors: [], count: 6, totalBytes: 12, maxPayloadBytes: 4,
    payloads: ["", " a ", "é", "😀", "x", "y\r"],
  });
  assert.equal(workflow.validatePayloads([]).valid, false);
  assert.equal(workflow.validatePayloads([null]).valid, false);
  assert.equal(workflow.validatePayloads(Array(10000).fill("")).valid, true);
  assert.match(workflow.validatePayloads(Array(10001).fill("")).errors[0], /10000/);
  assert.equal(workflow.validatePayloads(["😀".repeat(16384)]).valid, true);
  assert.match(workflow.validatePayloads(["😀".repeat(16385)]).errors[0], /65536 bytes/);
  assert.equal(workflow.validatePayloads(Array(64).fill("a".repeat(65536))).valid, true);
  assert.match(workflow.validatePayloads(Array(65).fill("a".repeat(65536))).errors[0], /4194304 total bytes/);
});

for (const [label, prefix, suffix, line] of [
  ["first line", "", "", 1],
  ["second line", "small\n", "", 2],
  ["preceding empty line", "\n", "", 2],
  ["CRLF and whitespace lines", "\r\n \r\n", "\r\n", 3],
  ["CR-only lines", "small\r\r", "\r", 3],
]) test(`oversized payload guidance names the visible ${label} without changing its content`, () => {
  const oversized = "😀".repeat(16385);
  const payloads = workflow.payloadLines(prefix + oversized + suffix);
  const checked = workflow.validatePayloads(payloads);
  assert.equal(checked.valid, false);
  assert.equal(checked.errors[0], `Payloads line ${line} exceeds 64 KiB (65536 bytes). Shorten this line.`);
  assert.deepEqual(checked.payloads, payloads);
  assert.equal(checked.payloads[line - 1], oversized);
});

test("generic presets include an empty payload, stay bounded, and serialize losslessly", () => {
  assert.deepEqual(workflow.presets.map(preset => preset.id), ["text-boundaries", "number-boundaries"]);
  for (const preset of workflow.presets) {
    assert.ok(preset.payloads.includes(""));
    assert.equal(workflow.validatePayloads(preset.payloads).valid, true);
    assert.deepEqual(workflow.payloadLines(workflow.payloadText(preset.payloads)), preset.payloads);
    assert.ok(Object.isFrozen(preset.payloads));
  }
});

test("numeric ranges are inclusive when reachable and support safe descending integers", () => {
  assert.deepEqual(workflow.numericRange("1", "5", "2"), ["1", "3", "5"]);
  assert.deepEqual(workflow.numericRange(5, -1, -2), ["5", "3", "1", "-1"]);
  assert.deepEqual(workflow.numericRange(1, 4, 2), ["1", "3"]);
  assert.deepEqual(workflow.numericRange(3, 3, -5), ["3"]);
  assert.deepEqual(workflow.numericRange(Number.MAX_SAFE_INTEGER - 1, Number.MAX_SAFE_INTEGER), ["9007199254740990", "9007199254740991"]);
  assert.deepEqual(workflow.numericRange(-Number.MAX_SAFE_INTEGER, Number.MAX_SAFE_INTEGER, Number.MAX_SAFE_INTEGER), ["-9007199254740991", "0", "9007199254740991"]);
  // Every code of four digits.
  assert.equal(workflow.numericRange("0000", "9999").length, 10000);
  // A code of four digits: the server knows 0099 and not 99.
  assert.deepEqual(workflow.numericRange("0098", "0101"), ["0098", "0099", "0100", "0101"]);
  assert.deepEqual(workflow.numericRange("10", "08", "-1"), ["10", "09", "08"]);
  assert.deepEqual(workflow.numericRange("0", "10", "5"), ["0", "5", "10"]);
});

test("numeric ranges reject unsafe, fractional, missing, zero-step, reverse and oversized ranges before allocating", () => {
  for (const args of [["", 10, 1], [0, 1, ""], [1.2, 3, 1], [1, 3, 0], [1, 3, -1], [3, 1, 1], [1, 10001, 1], ["1e2", 200, 1], [false, 1, 1], [Infinity, 5, 1], [Number.MAX_SAFE_INTEGER + 1, 2, 1]]) {
    assert.throws(() => workflow.numericRange(...args), Error, String(args));
  }
});

for (const newline of ["\n", "\r\n"]) {
  test(`query and form candidates preserve literal values and duplicate offsets with ${JSON.stringify(newline)}`, () => {
    const raw = rawForm(undefined, newline);
    const candidates = workflow.candidates(raw);
    assert.deepEqual(candidates.map(candidate => [candidate.kind, raw.slice(candidate.start, candidate.end)]), [
      ["query", "a%2Bb"], ["query", "x+y"], ["query", ""], ["query", "a=b"],
      ["form", "one"], ["form", "two"], ["form", ""],
    ]);
    assert.deepEqual(candidates.slice(0, 2).map(candidate => candidate.label), ["Query: q (1)", "Query: q (2)"]);
    assert.deepEqual(candidates.slice(4, 6).map(candidate => candidate.label), ["Form: q (1)", "Form: q (2)"]);
    for (const candidate of candidates) {
      assert.deepEqual(Object.keys(candidate), ["kind", "label", "start", "end"]);
      const changed = workflow.replaceSelection(raw, candidate.start, candidate.end);
      assert.equal(changed.slice(0, candidate.start), raw.slice(0, candidate.start));
      assert.equal(changed.slice(candidate.start, candidate.end + 2), `§${raw.slice(candidate.start, candidate.end)}§`);
      assert.equal(changed.slice(candidate.end + 2), raw.slice(candidate.end));
    }
  });
}

test("absolute request targets, Unicode offsets and encoded parameter names stay draft-local", () => {
  const raw = "GET https://example.com/😀?na%6De=%2F&na%6De=é&x=😀#ignored=yes HTTP/1.1\nHost: example.com";
  const candidates = workflow.candidates(raw);
  assert.deepEqual(candidates.map(candidate => raw.slice(candidate.start, candidate.end)), ["%2F", "é", "😀"]);
  assert.equal(candidates[1].label, "Query: na%6De (2)");
  assert.equal(candidates[2].start, raw.indexOf("😀#"));
});

test("suggestions skip credential names, headers, existing markers and non-value parameters", () => {
  const raw = "GET /?q=ok&token=synthetic&password=synthetic&api_key=synthetic&session_id=synthetic&key=synthetic&q=$payload$&flag HTTP/1.1\nHost: example.com\nX-Query: q=header\nCookie: q=synthetic";
  assert.deepEqual(workflow.candidates(raw).map(candidate => raw.slice(candidate.start, candidate.end)), ["ok"]);
});

test("suggestions are capped without combining or rewriting duplicate keys", () => {
  const raw = `GET /?${Array.from({ length: 200 }, (_, i) => `q=${i}`).join("&")} HTTP/1.1\nHost: example.com`;
  const candidates = workflow.candidates(raw);
  assert.equal(candidates.length, workflow.limits.candidates);
  assert.equal(candidates.at(-1).label, "Query: q (128)");
  assert.equal(raw.slice(candidates.at(-1).start, candidates.at(-1).end), "127");
});

test("form suggestions reject binary, base64, truncated, encoded, ambiguous and non-form bodies while retaining safe query spans", () => {
  const cases = [
    [rawForm(), { bodyEncoding: "base64" }], [rawForm(), { previewTruncated: true }],
    [rawForm("q=\u0000"), {}], [rawForm("q=one\r\n"), {}], [rawForm("q=�"), {}],
    [rawForm().replace("Content-Type:", "Content-Encoding: gzip\nContent-Type:"), {}],
    [rawForm().replace("Content-Type:", "Content-Type: application/json\nContent-Type:"), {}],
    [rawForm().replace("application/x-www-form-urlencoded", "application/json"), {}],
    [rawForm().replace("application/x-www-form-urlencoded", "multipart/form-data"), {}],
  ];
  for (const [raw, options] of cases) {
    const candidates = workflow.candidates(raw, options);
    assert.ok(candidates.length > 0);
    assert.ok(candidates.every(candidate => candidate.kind === "query"));
  }
  assert.ok(workflow.candidates(rawForm().replace("Content-Type:", "Content-Encoding: identity\nContent-Type:")).some(candidate => candidate.kind === "form"));
});

test("selection marking keeps the original between marks, allows empty values, and rejects nested/partial markers and split characters", () => {
  assert.equal(workflow.replaceSelection("a=", 2, 2), "a=§§");
  assert.equal(workflow.replaceSelection("a=$&", 2, 4), "a=§$&§");
  for (const [start, end] of [[1, 2], [2, 4], [0, 8], [3, 3]]) {
    assert.throws(() => workflow.replaceSelection("$payload$", start, end), /overlaps a marked position/);
  }
  assert.throws(() => workflow.replaceSelection("q=§one§", 3, 4), /overlaps a marked position/);
  assert.throws(() => workflow.replaceSelection("a§b", 0, 3), /without §/);
  assert.equal(workflow.replaceSelection("$payload$", 9, 9), "$payload$§§");
  assert.throws(() => workflow.replaceSelection("😀", 1, 2), /complete character/);
  for (const [start, end] of [[-1, 0], [0, 3], [2, 1], [0.5, 1], [NaN, 1]]) {
    assert.throws(() => workflow.replaceSelection("ab", start, end), /current request/);
  }
});

test("expansion replaces all supported markers with the same literal payload and leaves scheme untouched", () => {
  const template = request({ scheme: "$payload$", host: "$payload$.example.com", method: "$payload$", path: "/$payload$/$payload$", headers: [{ name: "x-$payload$", value: "$payload$" }], body: "$payload$" });
  const snapshot = JSON.stringify(template), payload = "$1-$&-$$-$`-$'-$payload$";
  const expanded = workflow.expandTemplate(template, payload);
  assert.equal(expanded.scheme, "$payload$");
  assert.equal(expanded.host, `${payload}.example.com`);
  assert.equal(expanded.method, payload);
  assert.equal(expanded.path, `/${payload}/${payload}`);
  assert.deepEqual(expanded.headers, [{ name: `x-${payload}`, value: payload }]);
  assert.equal(expanded.body, payload);
  assert.equal(JSON.stringify(template), snapshot);
});

test("literal Host precedence ignores authority markers and chooses the first expanded Host", () => {
  const template = request({ host: "authority-$payload$.example.com", path: "/", headers: [{ name: "hOsT", value: "header-$payload$.example.com" }, { name: "Host", value: "second.example.com" }] });
  assert.equal(workflow.preflight(template, ["demo"]).markerCount, 1);
  assert.equal(workflow.expandTemplate(template, "demo").host, "header-demo.example.com");
  template.headers[0].value = "fixed.example.com";
  const checked = workflow.preflight(template, ["demo"]);
  assert.equal(checked.markerCount, 0);
  assert.match(checked.errors[0], /Mark at least one position/);
  assert.ok(!checked.warnings.some(warning => /Host markers/.test(warning)));
});

test("a marker in a header name can create Host after literal expansion", () => {
  const template = request({ host: "old.example.com", headers: [{ name: "$payload$", value: "new.example.com" }] });
  const expanded = workflow.expandTemplate(template, "Host");
  assert.equal(expanded.host, "new.example.com");
  assert.match(workflow.preflight(template, ["Host"]).warnings.join(" "), /Header-name markers/);
});

test("Content-Length normalization matches Rust UTF-8 sizing, each where it stands", () => {
  const template = request({ body: "q=$payload$", headers: [{ name: "content-length", value: "0" }, { name: "X-Keep", value: "yes" }, { name: "CONTENT-LENGTH", value: "20" }] });
  const expanded = workflow.expandTemplate(template, "é😀");
  assert.deepEqual(expanded.headers, [{ name: "content-length", value: "8" }, { name: "X-Keep", value: "yes" }, { name: "CONTENT-LENGTH", value: "8" }]);
  assert.deepEqual(workflow.expandTemplate(request({ body: "$payload$", headers: [] }), "x").headers, []);
  assert.equal(workflow.expandTemplate(template, "").headers.at(-1).value, "2");
});

test("base64 Content-Length uses decoded length only for canonical Rust STANDARD input", () => {
  for (const [body, length] of [["", "0"], ["YQ==", "1"], ["YWI=", "2"], ["YWJj", "3"], ["8J+YgA==", "4"]]) {
    const expanded = workflow.expandTemplate(request({ body, body_encoding: "base64", headers: [{ name: "content-length", value: "99" }] }), "x");
    assert.deepEqual(expanded.headers, [{ name: "content-length", value: length }]);
  }
  for (const body of ["YQ", "YR==", "YWJ=", "YQ==\n", "====", "A===", "-w=="]) {
    const expanded = workflow.expandTemplate(request({ body, body_encoding: "base64", headers: [{ name: "content-length", value: "99" }] }), "!");
    assert.deepEqual(expanded.headers, [{ name: "content-length", value: "99" }], body);
  }
  // A payload in a Base64 body is its own bytes, not more Base64.
  const expanded = workflow.expandTemplate(request({ body: "$payload$", body_encoding: "base64", headers: [{ name: "Content-Length", value: "99" }] }), "YQ==");
  assert.equal(expanded.headers[0].value, "4");
});

const bytes = (...codes) => String.fromCharCode(...codes);

test("a binary body keeps its positions between Base64 pieces and shows byte A7 apart from them", () => {
  const stored = `${btoa(bytes(0x89, 0xa7, 0x0d, 0x0a))}§${btoa(bytes(0xa7, 0xff))}§${btoa("x")}$payload$`;
  const shown = workflow.showBinaryBody(stored);
  assert.equal(shown, `${bytes(0x89)}${workflow.BYTE_A7}\r\n§${workflow.BYTE_A7}${bytes(0xff)}§x$payload$`);
  assert.equal(workflow.storeBinaryBody(shown), stored);
  // No positions: plain Base64, as a binary draft has always been.
  assert.equal(workflow.storeBinaryBody(bytes(0x00, 0x0d)), btoa(bytes(0x00, 0x0d)));
  // A typed pair of § is a position, a lone § is byte A7, and a character
  // above U+00FF can only have been typed: it goes as UTF-8.
  assert.equal(workflow.storeBinaryBody("a§b§c§한"), `${btoa("a")}§${btoa("b")}§${btoa("c\xa7\xed\x95\x9c")}`);
  assert.equal(workflow.showBinaryBody("QUJ§QQ==§"), null);
});

test("a payload goes into a binary body as its UTF-8 bytes, as src/fuzzer.rs does", () => {
  const template = request({
    method: "POST", path: "/upload", body_encoding: "base64",
    body: `${btoa(bytes(0x89, 0xa7))}§${btoa(bytes(0xa7, 0xff))}§$payload$`,
    headers: [{ name: "Host", value: "example.com" }, { name: "Content-Length", value: "1" }],
  });
  const first = workflow.expandTemplate(template, "é", { position: 0 });
  assert.equal(atob(first.body), bytes(0x89, 0xa7, 0xc3, 0xa9));
  assert.equal(first.headers.at(-1).value, "4");
  assert.equal(atob(workflow.expandTemplate(template, "x", { position: 1 }).body), bytes(0x89, 0xa7, 0xa7, 0xff) + "x");
  assert.equal(atob(workflow.expandTemplate(template, "x").body), bytes(0x89, 0xa7) + "xx");
});

test("preflight takes binary body positions and refuses a body that is not Base64 around them", () => {
  const checked = workflow.preflight(request({ path: "/", body: `${btoa("ab")}§${btoa("c")}§`, body_encoding: "base64" }), ["x"]);
  assert.equal(checked.valid, true);
  assert.equal(checked.markerCount, 1);
  assert.doesNotMatch(checked.warnings.join(" "), /header or query positions/);
  assert.equal(atob(checked.samples[0].request.body), "abx");
  const refused = workflow.preflight(request({ path: "/", body: "QUJ§QQ==§", body_encoding: "base64" }), ["x"]);
  assert.equal(refused.valid, false);
  assert.match(refused.errors.join(" "), /not valid Base64 around its positions/);
  // Base64 sends 4 bytes for every 3, which the size estimate counts.
  const large = workflow.preflight(request({ path: "/", body: "§§", body_encoding: "base64" }), ["x".repeat(300)]);
  const sent = large.samples[0].request;
  const fields = [sent.scheme, sent.host, sent.method, sent.path, sent.body, ...sent.headers.flatMap(h => [h.name, h.value])].join("").length;
  assert.ok(large.maxExpandedRequestBytes >= fields, `${large.maxExpandedRequestBytes} < ${fields}`);
});

test("preflight reports one planned request per payload, repeated markers, exact counts and normalized samples", () => {
  const template = request({ method: "POST", body: "$payload$", headers: [{ name: "Host", value: "example.com" }, { name: "Content-Length", value: "0" }] });
  const checked = workflow.preflight(template, ["", "é\r", "😀", "extra"], { httpVersion: "HTTP/2" });
  assert.equal(checked.valid, true);
  assert.equal(checked.markerCount, 2);
  assert.equal(checked.payloadCount, 4);
  assert.equal(checked.requestCount, 4);
  assert.equal(checked.totalPayloadBytes, 11);
  assert.equal(checked.httpVersion, "HTTP/2");
  assert.equal(checked.samples.length, 3);
  assert.equal(checked.samples[1].payload, "é");
  assert.equal(checked.samples[1].request.path, "/items?q=é");
  assert.equal(checked.samples[1].request.body, "é");
  assert.deepEqual([...checked.warnings], []);
  assert.match(workflow.preflight(template, ["a"], { replaceRules: true }).warnings.join(" "), /Replace rules apply/);
  const sniper = workflow.preflight(template, ["", "é\r", "😀", "extra"], { attackType: "sniper" });
  assert.equal(sniper.requestCount, 8, "each of the two positions takes every payload");
  assert.deepEqual(sniper.samples.map(sample => sample.position), [0, 0, 0]);
});

test("Sniper fills one position and keeps the others, as src/fuzzer.rs does", () => {
  const template = request({ path: "/search?q=§test§&page=§1§" });
  assert.equal(workflow.expandTemplate(template, "x", { position: 0 }).path, "/search?q=x&page=1");
  assert.equal(workflow.expandTemplate(template, "x", { position: 1 }).path, "/search?q=test&page=x");
  assert.equal(workflow.expandTemplate(template, "x").path, "/search?q=x&page=x", "Battering ram");
  const legacy = request({ path: "/a/$payload$?q=§test§" });
  assert.equal(workflow.expandTemplate(legacy, "x", { position: 1 }).path, "/a/?q=x");
  assert.deepEqual(workflow.planRequests("sniper", 2, 3), [[0, 0], [0, 1], [0, 2], [1, 0], [1, 1], [1, 2]]);
  assert.deepEqual(workflow.planRequests("battering_ram", 2, 3), [[null, 0], [null, 1], [null, 2]]);
});

test("encoding keeps a payload one value where it goes, as src/fuzzer.rs does", () => {
  const payload = "../a b&c=d%27\"<x>#";
  assert.equal(workflow.encodeUrlPayload(payload), "../a%20b%26c%3Dd%27%22%3Cx%3E%23");
  assert.equal(workflow.encodeUrlPayload("é"), "%C3%A9");
  const template = request({ method: "POST", path: "/p?q=§§&n=1", body: '{"v":"§§"}' });
  const built = workflow.expandTemplate(template, payload, { urlEncode: true });
  assert.equal(built.path, "/p?q=../a%20b%26c%3Dd%27%22%3Cx%3E%23&n=1");
  assert.equal(built.body, '{"v":"../a b&c=d%27\\"<x>#"}');
  assert.equal(workflow.expandTemplate(template, "a b").path, "/p?q=a b&n=1");
});

test("URL encoding keeps a payload one value in a form too, as src/fuzzer.rs does", () => {
  const headers = [{ name: "content-type", value: "Application/X-WWW-Form-Urlencoded; charset=utf-8" }];
  const template = request({ method: "POST", path: "/login", headers, body: "user=§admin§&password=§x§&go=1" });
  const btoa = text => Buffer.from(text).toString("base64");
  const bytes = { ...template, body_encoding: "base64", body: `${btoa("user=")}§${btoa("admin")}§${btoa("&password=")}§${btoa("x")}§${btoa("&go=1")}` };
  const options = { position: 1, urlEncode: true };
  for (const [payload, sent] of [
    ["sun shine&1", "sun%20shine%261"],
    ["a+b=c é", "a%2Bb%3Dc%20%C3%A9"],
    ["%27%20or", "%27%20or"],
    ["100%", "100%25"],
    ["50%off%4", "50%25off%254"],
  ]) {
    const expected = `user=admin&password=${sent}&go=1`;
    assert.equal(workflow.expandTemplate(template, payload, options).body, expected);
    assert.equal(Buffer.from(workflow.expandTemplate(bytes, payload, options).body, "base64").toString(), expected);
    assert.equal(workflow.expandTemplate(template, payload, { position: 1 }).body, `user=admin&password=${payload}&go=1`);
    for (const each of [template, bytes]) {
      const large = payload.repeat(300);
      const checked = workflow.preflight(each, [large], { attackType: "sniper", urlEncode: true });
      assert.ok(checked.maxExpandedRequestBytes >= workflow.expandTemplate(each, large, options).body.length);
    }
  }
  const json = { ...template, body: '{"user":"§admin§","password":"§x§"}' };
  assert.equal(workflow.expandTemplate(json, "a b&c", options).body, '{"user":"admin","password":"a b&c"}');
});

test("a payload in a JSON string stays one value, as src/fuzzer.rs does", () => {
  const payload = 'a"b\\c\n\u0001é/', escaped = 'a\\"b\\\\c\\n\\u0001é/';
  const quote = '{"id":§1§,"it\\"s":"§x§"}';
  for (const [body, position, sent] of [
    [quote, 1, `{"id":1,"it\\"s":"${escaped}"}`],
    [quote, 0, `{"id":${payload},"it\\"s":"x"}`],
    [quote, null, `{"id":${payload},"it\\"s":"${escaped}"}`],
    ['[§"x"§,"$payload$"]', 1, `["x","${escaped}"]`],
    ['{{"§x§"}}', null, `{{"${payload}"}}`],
    ['say "§x§"', null, `say "${payload}"`],
  ]) {
    const template = request({ method: "POST", path: "/login", body });
    const built = urlEncode => workflow.expandTemplate(template, payload, { position, urlEncode }).body;
    assert.equal(built(true), sent);
    assert.equal(built(false), sent.replace(escaped, () => payload));
    const checked = workflow.preflight(template, [payload.repeat(300)], { attackType: "sniper", urlEncode: true });
    assert.ok(checked.maxExpandedRequestBytes >= workflow.expandTemplate(template, payload.repeat(300), { position, urlEncode: true }).body.length);
  }
  const btoa = text => Buffer.from(text, "latin1").toString("base64");
  const binary = request({ method: "POST", path: "/login", body: `${btoa('{"n":"\xff')}§${btoa("x")}§${btoa('"}')}`, body_encoding: "base64" });
  assert.deepEqual(Buffer.from(workflow.expandTemplate(binary, payload, { urlEncode: true }).body, "base64"),
    Buffer.concat([Buffer.from('{"n":"\xff', "latin1"), Buffer.from(escaped), Buffer.from('"}')]));
});

test("an attack sends at most the backend's request limit", () => {
  const template = request({ path: "/" + "§a§".repeat(20) });
  const checked = workflow.preflight(template, Array(5000).fill("x"), { attackType: "sniper" });
  assert.equal(checked.requestCount, 100000);
  assert.match(checked.errors.join(" "), /at most 50000/);
  assert.equal(workflow.preflight(template, Array(5000).fill("x")).valid, true, "Battering ram sends one request per payload");
});

test("effective targets preserve overrides, explicit ports, IPv6 and payload-dependent Host", () => {
  const host = "$payload$.example.com:8080";
  const template = request({ host, headers: [{ name: "Host", value: host }] });
  const checked = workflow.preflight(template, ["one", "two"]);
  assert.equal(checked.effectiveTarget, "https://$payload$.example.com:8080");
  assert.equal(checked.samples[0].effectiveTarget, "https://one.example.com:8080");
  assert.equal(checked.samples[1].effectiveTarget, "https://two.example.com:8080");
  const overridden = workflow.preflight(template, ["one"], { target: { scheme: "http", host: "::1", port: "9000" } });
  assert.equal(overridden.effectiveTarget, "http://[::1]:9000");
  assert.equal(overridden.samples[0].request.host, "one.example.com:8080");
  assert.equal(workflow.preflight(template, ["x"], { target: { host: "destination.example.com" } }).effectiveTarget, "https://destination.example.com:8080");
  assert.equal(workflow.preflight(request(), ["x"]).effectiveTarget, "https://example.com:443");
});

test("preflight marker and expanded byte limits mirror backend field accounting", () => {
  const marker = workflow.MARKER;
  assert.equal(workflow.preflight(request({ path: marker.repeat(128) }), [""]).valid, true);
  assert.match(workflow.preflight(request({ path: marker.repeat(129) }), [""]).errors.join(" "), /128/);
  const oversized = workflow.preflight(request({ path: marker.repeat(65) }), ["a".repeat(65536)]);
  assert.equal(oversized.valid, false);
  assert.match(oversized.errors.join(" "), /4194304/);
  assert.equal(oversized.samples.length, 0);
  const template = request({ host: marker.repeat(128), path: "/", headers: [{ name: "Host", value: `header-${marker}.example.com` }] });
  const checked = workflow.preflight(template, ["a".repeat(65536)]);
  assert.equal(checked.valid, true);
  assert.equal(checked.markerCount, 1);
  assert.equal(checked.maxExpandedRequestBytes, Buffer.byteLength("https") + Buffer.byteLength(template.host) + 3 + 1 + 4 + Buffer.byteLength("header-.example.com") + 65536);
});

test("expanded byte accounting measures UTF-8, including non-marker fields", () => {
  const template = request({ path: "/é/$payload$", body: "😀$payload$", headers: [{ name: "X-Text", value: "é" }] });
  const checked = workflow.preflight(template, ["", "😀"]);
  const expanded = workflow.expandTemplate(template, "😀");
  const fields = [expanded.scheme, expanded.host, expanded.method, expanded.path, expanded.body, ...expanded.headers.flatMap(header => [header.name, header.value])];
  assert.equal(checked.maxExpandedRequestBytes, fields.reduce((sum, value) => sum + Buffer.byteLength(value), 0));
});

test("preflight samples are bounded and never silently truncate generated request objects", () => {
  const checked = workflow.preflight(request({ body: workflow.MARKER.repeat(32) }), Array(5000).fill("a".repeat(800)));
  assert.equal(checked.valid, true);
  assert.ok(checked.samples.length < 3);
  assert.equal(checked.samples.length + checked.samplesOmitted, 3);
  assert.ok(checked.samples.every(sample => sample.request.body === "a".repeat(800 * 32)));
  assert.match(checked.warnings.join(" "), /too large to preview/);
  const oversizedSample = workflow.preflight(request(), ["a".repeat(65536)]);
  assert.equal(oversizedSample.valid, true);
  assert.equal(oversizedSample.samples.length, 0);
  assert.equal(oversizedSample.samplesOmitted, 1);
});

test("truncated request bodies fail setup while a base64 body without positions is sent as it is", () => {
  assert.equal(workflow.preflight(request({ preview_truncated: true }), ["x"]).valid, false);
  const checked = workflow.preflight(request({ body: "YQ==", body_encoding: "base64" }), ["x"]);
  assert.equal(checked.valid, true);
  assert.doesNotMatch(checked.warnings.join(" "), /encoded text/);
  assert.equal(checked.samples[0].request.body, "YQ==");
});

test("helpers reject missing validated request models without exposing traffic in errors", () => {
  assert.throws(() => workflow.preflight({}, ["x"]), /validated by the request editor/);
  assert.throws(() => workflow.expandTemplate(request(), null), /Payload must be a string/);
});


test('marker edits preserve originals and reject malformed pairing, surrogate and CRLF splits', () => {
  assert.equal(workflow.clearPositions('§original§/$payload$/§§/lone§'), 'original///lone§');
  assert.equal(workflow.clearPositions('§$payload$§'), '$payload$');
  assert.equal(workflow.replaceSelection('abc', 1, 1), 'a§§bc');
  assert.throws(() => workflow.replaceSelection('§abc', 2, 3), /unmatched/);
  assert.throws(() => workflow.replaceSelection('a\r\nb', 2, 2), /line break/);
  assert.throws(() => workflow.replaceSelection('😀', 1, 1), /complete character/);
  assert.throws(() => workflow.replaceSelection('§abc§', 2, 2), /overlaps/);
});

test('raw request marker editing is field bounded and preserves mixed line endings', () => {
  const raw = 'GET /§a§/literal§ HTTP/1.1\nHost: example.com\r\nX-§: value§\n\n§line\r\nbody§';
  assert.equal(workflow.clearRequestPositions(raw), 'GET /a/literal§ HTTP/1.1\nHost: example.com\r\nX-§: value§\n\nline\r\nbody');
  const unmarked = 'GET /literal§ HTTP/1.1\r\nHost: example.com\r\nX-Note: value\r\n\r\n';
  const at = unmarked.indexOf('value');
  assert.equal(workflow.markRequestSelection(unmarked, at, at + 5), unmarked.replace('value', '§value§'));
  assert.throws(() => workflow.markRequestSelection(raw, raw.indexOf('X-'), raw.indexOf('value') + 5), /one request field/);
  assert.equal(workflow.clearRequestPositions('GET https://example.com/§a§ HTTP/1.1\r\n\r\n'), 'GET https://example.com/a HTTP/1.1\r\n\r\n');
});

test('targeted removal keeps originals and only removes unambiguous selected positions', () => {
  const raw = 'GET /§one§/§two§/$payload$/literal§ HTTP/1.1\r\nHost: example.com\r\n\r\n';
  const a = raw.indexOf('§one§'), b = raw.indexOf('§two§');
  for (const [from, to] of [[a + 1, a + 1], [a, a + 5], [a + 2, a + 3]]) {
    const result = workflow.removeRequestSelection(raw, from, to);
    assert.equal(result.text, raw.replace('§one§', 'one'));
    assert.equal(result.text.slice(result.from, result.to), 'one');
  }
  assert.equal(workflow.removeRequestSelection(raw, a, b + 5).text, raw.replace('§one§/§two§', 'one/two'));
  const legacy = raw.indexOf('$payload$');
  assert.equal(workflow.removeRequestSelection(raw, legacy + 2, legacy + 2).text, raw.replace('$payload$', ''));
  for (const [from, to] of [[a, a], [a + 5, a + 5], [0, 0], [a + 2, b + 5], [a, b + 2]]) {
    assert.throws(() => workflow.removeRequestSelection(raw, from, to));
  }
  const empty = 'GET /§§ HTTP/1.1\r\n\r\n';
  assert.equal(workflow.removeRequestSelection(empty, 6, 6).text, 'GET / HTTP/1.1\r\n\r\n');
});

test('targeted removal respects request fields, literal syntax, Unicode and unchanged raw bytes', () => {
  const raw = 'GET /literal§ HTTP/1.1\r\nX-§: value§\nOther: §한😀글§\r\n\r\n§line\r\nbody§';
  const from = raw.indexOf('§한'), to = raw.length;
  assert.equal(workflow.removeRequestSelection(raw, from, to).text, raw.replace('§한😀글§', '한😀글').replace('§line\r\nbody§', 'line\r\nbody'));
  assert.throws(() => workflow.removeRequestSelection(raw, raw.indexOf('😀') + 1, raw.indexOf('😀') + 1), /complete character/);
  assert.throws(() => workflow.removeRequestSelection(raw, raw.lastIndexOf('\r\n') + 1, raw.lastIndexOf('\r\n') + 1), /line break/);
  assert.throws(() => workflow.removeRequestSelection(raw, raw.indexOf('literal'), raw.indexOf('Other')), /marked position/);
  const escaped = 'GET /\\§value\\§ HTTP/1.1\n\n';
  assert.equal(workflow.removeRequestSelection(escaped, 8, 8).text, 'GET /\\value\\ HTTP/1.1\n\n');
  const nested = 'GET /§$payload$§ HTTP/1.1\n\n';
  assert.throws(() => workflow.removeRequestSelection(nested, 7, 7), /expose another position/);
  for (const offsets of [[-1, 0], [2, 1], [0, raw.length + 1], [NaN, 1]]) assert.throws(() => workflow.removeRequestSelection(raw, ...offsets));
});


test('targeted removal rejects marker exposure across the removed delimiters too', () => {
  const raw = 'GET /$pay§load§$ HTTP/1.1\r\n\r\n';
  assert.throws(() => workflow.removeRequestSelection(raw, raw.indexOf('load'), raw.indexOf('load')), /expose another position/);
});


test('targeted legacy removal cannot join payload-token fragments into a new position', () => {
  const raw = 'POST / HTTP/1.1\r\nHost: example.com\r\n\r\n$pay$payload$load$';
  const at = raw.indexOf('$payload$');
  assert.throws(() => workflow.removeRequestSelection(raw, at, at + 9), /expose another position/);
});

// What build_request_with in src/fuzzer.rs does.
test("a sample is the request that the engine sends, and goes where that goes", () => {
  const length = (value, options) => workflow.expandTemplate(
    request({ path: "/", body: "§hello§", headers: [{ name: "Content-Length", value }, { name: "X-Keep", value: "yes" }] }), "+5", options).headers;
  assert.equal(length("3")[0].value, "2");
  assert.equal(length("§3§")[0].value, "+5", "a marked length is the payload's");
  assert.equal(length("§3§", { position: 1 })[0].value, "3");
  assert.equal(length("3", { setsLength: false })[0].value, "3");

  const namesAServer = (host) => !/[\s/]/.test(host);
  const marked = request({ host: "§a.example.com§", path: "/", headers: [{ name: "Host", value: "§a.example.com§" }] });
  const goesTo = (payload, target) => workflow.preflight(marked, [payload], { namesAServer, target }).samples[0].effectiveTarget;
  assert.equal(goesTo("b.example.com:81"), "https://b.example.com:81");
  assert.equal(goesTo("a.example.com/x"), "https://a.example.com:443", "no server has that name");
  assert.equal(goesTo("a.example.com/x", { scheme: "http", host: "127.0.0.1", port: "8080" }), "http://127.0.0.1:8080");
  const kept = workflow.preflight(request({ path: "/§a§", body: "ab", headers: [{ name: "Content-Length", value: "9" }] }), ["b"], { setsLength: false });
  assert.equal(kept.samples[0].request.headers[0].value, "9");
});

test("a target with a space can be marked, and its marks taken away", () => {
  const raw = "GET /?q=a b HTTP/1.1\nHost: example.com";
  const at = raw.indexOf("a b");
  const marked = workflow.markRequestSelection(raw, at, at + 3);
  const text = typeof marked === "string" ? marked : marked.text;
  assert.equal(text, "GET /?q=§a b§ HTTP/1.1\nHost: example.com");
  assert.equal(workflow.clearRequestPositions(text), raw);
  assert.equal(workflow.removeRequestSelection(text, at + 2, at + 2).text, raw);
  assert.equal(workflow.clearRequestPositions("GET /?q=§a§ b&z=§c§ d HTTP/1.1\n"), "GET /?q=a b&z=c d HTTP/1.1\n");
  assert.throws(() => workflow.markRequestSelection(raw, at, raw.indexOf("HTTP") + 2), /one request field/);
  assert.deepEqual(workflow.candidates(raw).map(({ start, end }) => raw.slice(start, end)), ["a b"]);
});

test("the rule for a selected value finds the same place in the other responses, or nothing", () => {
  const head = "HTTP/1.1 200\nContent-Type: application/json\nSet-Cookie: xsid=no; Path=/\nSet-Cookie: sid=abc; Path=/\nX-User: Ann Lee\n\n";
  const rule = (body, value, nth = 1) => {
    const text = head + body;
    let at = -1;
    for (let i = 0; i < nth; i += 1) at = text.indexOf(value, at + 1);
    return workflow.valueRule(text, at, at + value.length);
  };
  const taken = (found, ...bodies) => bodies.map(body => new RegExp(found.pattern).exec(body)?.[found.group]);
  const answer = (id, email, more = [{ email: "b@example.com" }]) => ({ id, owner: { id: id + 6, email }, more });
  const [ann, ben, none, renamed] = [answer(1, "ann@example.com"), answer(2, 'b"en@example.com'), answer(3, null), answer(4, 12)]
    .map(value => JSON.stringify(value));
  const pane = JSON.stringify(JSON.parse(ann), null, 2);
  // The pane lays JSON out anew. What stands at that place in another response
  // counts, and never a value of the same name further on.
  for (const text of [pane, ann]) {
    const email = rule(text, "ann@example.com");
    assert.equal(email.variable_name, "email");
    assert.deepEqual(taken(email, ann, ben, none, renamed), ["ann@example.com", 'b\\"en@example.com', undefined, undefined]);
    assert.deepEqual(taken(rule(text, '"ann@example.com"'), ben), ['b\\"en@example.com']);
    assert.deepEqual(taken(rule(text, "7"), ann, ben), ["7", "8"], "the second id, not the first");
    assert.deepEqual(taken(rule(text, "b@example.com"), ann, none), ["b@example.com", "b@example.com"]);
    assert.deepEqual(taken(rule(text, "ann"), ann), ["ann"], "a part ends where it ended");
  }
  const page = (user, sum) => `<table><tr><td>1</td><td>${user}</td></tr></table>\r\n<p>Balance: ${sum} EUR</p><input name="csrf" value="${sum}x">`;
  const shown = page("Ann & Co", "12.50").replace("\r\n", "\n");
  assert.deepEqual(taken(rule(shown, "Ann & Co"), page("Ben", 7)), ["Ben"]);
  assert.deepEqual(taken(rule(shown, "12.50"), page("Ben", 7)), ["7"]);
  assert.deepEqual(taken(rule(shown, "12.50x"), page("Ben", 7)), ["7x"]);

  const plain = ({ variable_name, source, pattern }) => [variable_name, source, pattern];
  assert.deepEqual(plain(rule("", "Ann Lee")), ["X-User", "response_header", "X-User"]);
  const cookie = rule("", "abc");
  assert.deepEqual([cookie.variable_name, cookie.source], ["sid", "response_header"]);
  assert.match(cookie.pattern, /^Set-Cookie: /);
  assert.deepEqual(["xsid=no; Path=/", "sid=q1; Path=/"].map(value => new RegExp(cookie.pattern.slice(12)).exec(value)?.[1]), [undefined, "q1"]);

  assert.throws(() => rule("", "200"), /in a header or in the body/);
  assert.throws(() => rule("", "Content-Type"), /in a header or in the body/);
  assert.throws(() => rule("one\ntwo", "one\ntwo"), /one value on one line/);
  assert.throws(() => rule("one", " \n"), /one value on one line/);
  assert.throws(() => workflow.valueRule(head, -1, -1), /one value on one line/);
  // Each one before it costs the server time on every response it reads.
  assert.throws(() => rule(`${'"a":1,'.repeat(101)}"a":77`, "77"), /Too many/);
  assert.deepEqual(taken(rule(`${'"a":1,'.repeat(100)}"a":77`, "77"), `${'"a":1,'.repeat(100)}"a":78`), ["78"]);
  // In a class, Rust reads a bare [ as the start of another.
  assert.match(rule("item: foo[1]", "foo").pattern, /\[\^[^[]*\\\[\]\+/);
});

// Pretty shows a page by its tags and JSON by its fields. The rule once counted
// the lines of that, which the response does not have: Chrome's engine tried
// every way to find them, and a page with enough lines gave another value.
test("a value picked in Pretty is the one of the response as it came", () => {
  const { prettyFormat } = loadFunctions(["prettyFormat", "prettyMarkup", "prettyJsonText", "markupTagEnd"], { readableMessage: message => message });
  let rule = null, said = "";
  const { showFuzzerSelection } = loadFunctions(["showFuzzerSelection"], {
    window: { SniperFuzzerWorkflow: workflow }, buildRawResponse: record => record.raw,
    setFuzzerShownValue: found => { rule = found; }, showToast: text => { said = text; },
  });
  const pick = (type, body, value, { nth = 1, raw = false, head = "" } = {}) => {
    const whole = `HTTP/1.1 200\nContent-Type: ${type}${head}\n\n${body}`;
    // The editor has no carriage returns.
    const text = (raw ? whole : prettyFormat(whole, { content_type: type })).replace(/\r/g, "");
    let at = -1;
    for (let i = 0; i < nth; i += 1) at = text.indexOf(value, at + 1);
    assert.ok(at > 0, `${value} in ${text}`);
    [rule, said] = [null, ""];
    showFuzzerSelection({ raw: whole }, { text, from: at, to: at + value.length });
    return body => (rule ? new RegExp(rule.pattern).exec(body)?.[1] : said);
  };
  const html = "text/html; charset=utf-8";
  const list = (lines, end = "\n") => user => `${`<li>Item</li>${end}`.repeat(lines)}<p>Owner: <b>${user}</b></p>`;
  assert.equal(pick(html, list(24)("ann"), "ann")(list(24)("ben")), "ben");

  const page = user => `<table><tr><th>User</th><td>${user}</td></tr></table>\r\n<script>\r\n  var a = 1;\r\n${"  go(a);\r\n".repeat(9)}  var user = "${user}";\r\n</script>`;
  for (const raw of [false, true]) {
    assert.equal(pick(html, page("ann"), "ann", { raw })(page("ben")), "ben");
    const inScript = pick(html, page("ann"), "ann", { raw, nth: 2 });
    assert.equal(rule.variable_name, "user");
    assert.equal(inScript(page("ben")), "ben");
    const json = user => JSON.stringify({ list: ["ann", { note: "a \\/ \u00e9 \"ann\"" }, 3], user });
    assert.equal(pick("application/json", json("ann"), "ann", { raw, nth: 3 })(json("ben")), "ben");
    assert.equal(pick("application/json", json("ann"), "3", { raw })(json("ben").replace("3", "4")), "4");
  }

  for (const end of ["\n", ""]) {
    const long = list(2000, end), began = performance.now();
    assert.equal(pick(html, long("ann"), "ann")(long("ben")), "ben");
    const rows = `<i>${"</i><i>".repeat(100)}`;
    assert.equal(pick(html, `${rows}ann</i>${long("")}`, "ann")(`${rows}ben</i>${long("")}`), "ben");
    assert.ok(performance.now() - began < 30_000, "no way to match is tried twice");
  }

  // The server takes the first header that the rule fits.
  const cookies = "\nset-cookie: lang=en; Path=/x\nset-cookie: user=ann; Path=/y";
  for (const value of ["user=ann; Path=/y", "/y"]) {
    assert.equal(pick(html, "", value, { head: cookies })(""), "The column would show an earlier set-cookie.");
  }
  // One that only begins like the selected value has another.
  for (const [earlier, its, value, nth] of [
    ["set-cookie: a=1; Path=/app", "set-cookie: b=2; Path=/", "/", 3],
    ["set-cookie: a=1; Max-Age=36000", "set-cookie: b=2; Max-Age=3600", "3600", 2],
    ["vary: Accept-Encoding", "vary: Accept", "Accept", 2],
  ]) {
    const head = `\n${earlier}\n${its}`, name = its.split(":")[0];
    assert.equal(pick("x", "", value, { head, nth })(""), `The column would show an earlier ${name}.`);
    pick("x", "", value, { head: `\n${its}\n${earlier}`, nth: nth - 1 });
    assert.ok(rule, "and as the first it is taken");
  }
  const lists = `\nx-list: ${"a; ".repeat(40)}b\nx-list: ${"a; ".repeat(42)}ann`, began = performance.now();
  pick(html, "", "ann", { head: lists });
  assert.equal(new RegExp(rule.pattern.slice("x-list: ".length)).exec(`${"a; ".repeat(42)}ben`)[1], "ben");
  assert.ok(performance.now() - began < 30_000, "nor in an earlier header that has too few");
  assert.equal(pick(html, "", "ann", { head: cookies })(""), undefined);
  assert.equal(rule.pattern.split(":")[0], "set-cookie");
  assert.equal(pick(html, "", "/x", { head: cookies }) && rule.variable_name, "Path");
});

test("Pitchfork sends line N of every position's list, and says which list ends first", () => {
  const template = { scheme: "https", host: "example.com", method: "POST", path: "/login?next=§/§", headers: [
    { name: "Host", value: "example.com" }, { name: "Content-Type", value: "application/x-www-form-urlencoded" },
    { name: "Content-Length", value: "1" }], body: "user=§a§&password=$payload$", body_encoding: "utf8", preview_truncated: false };
  const lists = [["/x y", "/2", "/3"], ["ann", "ben"], ["p&w", "100%", "z"], ["of a position that was taken away"]];
  const sent = workflow.preflight(template, lists, { attackType: "pitchfork", urlEncode: true });
  assert.deepEqual([sent.valid, sent.requestCount, sent.shortest, sent.payloadLists.length], [true, 2, 1, 3]);
  assert.deepEqual(sent.samples.map(({ request }) => [request.path, request.body]), [
    ["/login?next=/x%20y", "user=ann&password=p%26w"], ["/login?next=/2", "user=ben&password=100%25"]]);
  assert.equal(sent.samples[0].request.headers[2].value, String("user=ann&password=p%26w".length));
  assert.equal(workflow.preflight(template, lists.map(list => list.slice(0, 1)), { attackType: "pitchfork" }).shortest, null);

  const lacks = workflow.preflight(template, [["x"], []], { attackType: "pitchfork" });
  assert.deepEqual([lacks.requestCount, lacks.errors], [0, ["Position 2 has no payloads."]]);
  assert.deepEqual(workflow.preflight(template, [], { attackType: "pitchfork" }).errors, ["Fuzzer needs at least one payload."]);
  // Each payload counts once, in its own position.
  const large = "x".repeat(workflow.limits.payloadBytes);
  const many = { ...template, headers: template.headers.slice(0, 1), path: "/", body: "$payload$".repeat(65) };
  assert.equal(workflow.preflight(many, [[large], ...Array(64).fill(["x"])], { attackType: "pitchfork" }).valid, true);
  assert.equal(workflow.preflight(many, Array(65).fill([large]), { attackType: "pitchfork" }).valid, false);
});

test("the draft's text keeps the list of each position", () => {
  const rust = fs.readFileSync(path.join(__dirname, "../src/fuzzer.rs"), "utf8");
  assert.ok(rust.includes(`pub const NEXT_LIST: &str = "${workflow.NEXT_LIST}";`));
  assert.deepEqual(workflow.payloadLists("a\nb\n"), ["a\nb\n"], "one list is the text as it was");
  let text = "a\n\n";
  for (const [at, list] of [[2, "x"], [1, "\n"], [2, ""], [0, "b"]]) {
    text = workflow.withPayloadList(text, at, list);
    assert.equal(workflow.payloadLists(text)[at], list);
  }
  assert.deepEqual(workflow.payloadLists(text), ["b", "\n", ""]);
});
