// Ordinary synthetic strings only. Load the production parser, importer and
// registered modal callbacks without app bootstrap, HTTP, cURL or Replay sends.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');
const { appSource, loadFunctions } = require('./frontend-test-helpers.cjs');

function fixture() {
  const nodes = new Map(), toasts = [], renders = [];
  const document = { activeElement: null, getElementById: id => nodes.get(id) || null };
  for (const id of ['curlImportModal', 'curlImportInput', 'closeCurlImportButton', 'applyCurlImportButton']) {
    const classes = new Set(id === 'curlImportModal' ? ['hidden'] : []);
    nodes.set(id, { id, value: '', handlers: new Map(),
      classList: { add: x => classes.add(x), remove: x => classes.delete(x), contains: x => classes.has(x) },
      focus() { document.activeElement = this; },
      addEventListener(type, callback) { this.handlers.set(type, callback); },
      click() { this.handlers.get('click')?.({ target: this }); },
    });
  }
  const modal = nodes.get('curlImportModal');
  const state = { replayTabs: [], activeReplayTabId: null, activeTool: 'history' };
  let nextId = 1;
  const c = loadFunctions([
    'parseCurlCommand', 'splitShellWords', 'decodeAnsiCStringEscape', 'shellQuote',
    'encodeCurlDataUrlencode', 'curlDataBinaryBodyIsPlainText', 'appendCurlGetQuery',
    'defaultHttpPortForScheme', 'rawPathFromUrlString', 'normalizedHeaders', 'headerNameEquals', 'headerValue',
    'applyCurlImport', 'openCurlImportModal', 'closeCurlImportModal', 'normalizeReplayHttpVersion',
    'normalizeRepeaterTargetInput', 'authorityToTargetState', 'stripIpv6Brackets', 'normalizePortValue',
    'hostHeaderDiffersFromUrl', 'httpRequestAuthoritiesEquivalent', 'normalizeHttpRequestAuthority',
    'buildUrlFromTarget', 'isDefaultPortForScheme', 'joinAuthority',
  ], {
    document, URL, TextEncoder, TextDecoder, state, compareLoadGeneration: 0, curlImportReturnFocus: null,
    HTTP_METHOD_TOKEN_RE: /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/,
    showToast: (...args) => toasts.push(args), createReplayTab: () => ({ id: `synthetic-${nextId++}` }),
    setActiveTool: tool => { state.activeTool = tool; },
    getCMView: () => ({ view: { focus() { document.activeElement = renders.at(-1); } } }),
    renderToolPanels: () => renders.push(JSON.parse(JSON.stringify(state.replayTabs.at(-1)))),
    scheduleWorkspaceStateSave() {}, // Explicitly inert: this fixture never saves a workspace.
    isModalVisible: node => !node.classList.contains('hidden'),
    getActiveModalAction: () => ({ modal }), restoreModalFocus() {},
  });
  const start = appSource.indexOf('  document.getElementById("closeCurlImportButton").addEventListener(');
  const end = appSource.indexOf('\n\n  els.retryDisplaySettingsButton.addEventListener(', start);
  assert.ok(start >= 0 && end > start);
  vm.runInContext(appSource.slice(start, end), c);
  const markup = fs.readFileSync(path.join(__dirname, '../web/index.html'), 'utf8');
  assert.match(markup, /id="applyCurlImportButton"[^>]*type="button"/);
  function importText(text) {
    nodes.get('curlImportInput').value = text;
    nodes.get('applyCurlImportButton').click();
  }
  return { c, state, nodes, modal, toasts, renders, importText };
}

function parsed(c, text) {
  const result = c.parseCurlCommand(text);
  assert.ok(result && !result.error, result?.error || 'Import failed');
  return result;
}
function headers(result, name) {
  return Array.from(result.headers).filter(h => h.name.toLowerCase() === name).map(h => h.value);
}

// The button of an empty Replay is gone by then, and takes the focus with it.
test('an import ends in the imported request', () => {
  const f = fixture();
  f.importText('curl https://example.com/synthetic');
  assert.equal(f.renders.length, 1);
  assert.equal(f.c.document.activeElement, f.renders[0]);
});

for (const option of ['-X MiXeD', '-XMiXeD', '--request MiXeD', '--request=MiXeD']) {
  test(`explicit method preserves the supplied token (${option})`, () => {
    const { c } = fixture();
    const result = parsed(c, `curl https://example.com/synthetic ${option} --data-raw ''`);
    assert.equal(result.method, 'MiXeD');
    assert.match(result.requestText, /^MiXeD \/synthetic HTTP\/1\.1\n/);
  });
}

for (const options of ['-X PATCH --head', '--head -X PATCH', '--request=PATCH -I', '-I --request=PATCH']) {
  test(`explicit method wins over HEAD mode in either order (${options})`, () => {
    const { c } = fixture();
    assert.equal(parsed(c, `curl https://example.com/synthetic ${options}`).method, 'PATCH');
  });
}

test('empty assignment methods fail like empty separate arguments', () => {
  const { c } = fixture();
  for (const options of ["--request=''", '--request=', "--request ''", "-X ''"]) {
    assert.match(c.parseCurlCommand(`curl https://example.com/synthetic ${options}`)?.error || '', /requires a value/);
  }
});

test('method inference, repeated explicit methods and invalid method feedback stay intact', () => {
  const { c } = fixture();
  for (const [options, method] of [['', 'GET'], ['--head', 'HEAD'], ["--data-raw ''", 'POST'],
    ["--data-raw '' --get", 'GET'], ['--get -X PATCH', 'PATCH'], ['-X POST --request PATCH', 'PATCH']]) {
    assert.equal(parsed(c, `curl https://example.com/synthetic ${options}`).method, method);
  }
  assert.match(c.parseCurlCommand("curl https://example.com/synthetic --request 'NOT A METHOD'").error, /Invalid HTTP method/);
});

for (const options of [
  `--json '{"x":1}' -H 'content-type: application/problem+json' -H 'ACCEPT: application/custom+json'`,
  `-H 'content-type: application/problem+json' -H 'ACCEPT: application/custom+json' --json '{"x":1}'`,
  `--json '{"x":' --header='content-type: application/problem+json' --json '1}' --header='ACCEPT: application/custom+json'`,
]) {
  test(`JSON default headers yield to explicit headers (${options})`, () => {
    const { c } = fixture();
    const result = parsed(c, `curl https://example.com/synthetic ${options}`);
    assert.deepEqual(headers(result, 'content-type'), ['application/problem+json']);
    assert.deepEqual(headers(result, 'accept'), ['application/custom+json']);
    assert.equal(result.body, '{"x":1}');
  });
}

test('JSON keeps repeated explicit headers in order and supplies only missing defaults', () => {
  const { c } = fixture();
  const result = parsed(c, `curl https://example.com/synthetic --json '{}' -H 'Accept: one' -H 'accept: two' -H 'X-Note: first' -H 'X-Note: second'`);
  assert.deepEqual(headers(result, 'accept'), ['one', 'two']);
  assert.deepEqual(headers(result, 'content-type'), ['application/json']);
  assert.deepEqual(headers(result, 'x-note'), ['first', 'second']);
  const defaults = parsed(c, `curl https://example.com/synthetic --json '{}' --json ''`);
  assert.deepEqual(headers(defaults, 'content-type'), ['application/json']);
  assert.deepEqual(headers(defaults, 'accept'), ['application/json']);
});

test('registered Import callback displays the current parse and never reuses an older successful result', () => {
  const f = fixture(); f.c.openCurlImportModal();
  f.importText(`curl https://example.com/first --json '{"x":1}' -H 'Content-Type: application/problem+json'`);
  assert.equal(f.state.replayTabs.length, 1);
  assert.equal(f.renders.length, 1);
  const first = JSON.stringify(f.state.replayTabs[0]);
  assert.deepEqual(headers(f.renders[0].baseRequest, 'content-type'), ['application/problem+json']);
  assert.equal(f.modal.classList.contains('hidden'), true);

  f.c.openCurlImportModal();
  assert.equal(f.nodes.get('curlImportInput').value, '');
  for (const text of ["curl https://example.com/second --data-raw 'unfinished", 'curl https://example.com/second --request=']) {
    f.importText(text);
    assert.equal(f.state.replayTabs.length, 1);
    assert.equal(f.renders.length, 1);
    assert.equal(JSON.stringify(f.state.replayTabs[0]), first);
    assert.equal(f.modal.classList.contains('hidden'), false);
    assert.equal(f.toasts.at(-1)[1], 'error');
  }
  f.importText(`curl --data-raw 'https://example.com/body-only?note=hello world' --url 'https://example.com/second?q=one' -X MiXeD`);
  assert.equal(f.state.replayTabs.length, 2);
  assert.equal(f.state.activeReplayTabId, f.state.replayTabs[1].id);
  assert.equal(f.renders[1].baseRequest.method, 'MiXeD');
  assert.equal(f.renders[1].baseRequest.path, '/second?q=one');
  assert.equal(f.renders[1].baseRequest.body, 'https://example.com/body-only?note=hello world');
  assert.equal(JSON.stringify(f.state.replayTabs[0]), first);
});

test('ordinary quoting, empty values, URL/body separation and malformed feedback remain explicit', () => {
  const f = fixture();
  for (const text of [
    `curl 'https://example.com/synthetic?q=one' --data-raw 'hello world'`,
    `curl --data-raw "hello world" --url="https://example.com/synthetic?q=one"`,
    `curl --data-raw hello' 'world https://example.com/synthetic?q=one`,
  ]) {
    const result = parsed(f.c, text);
    assert.equal(result.path, '/synthetic?q=one'); assert.equal(result.body, 'hello world');
  }
  for (const option of ['--data-raw', '--json']) {
    const result = parsed(f.c, `curl https://example.com/synthetic ${option} ''`);
    assert.equal(result.body, ''); assert.equal(result.method, 'POST'); assert.ok(result.requestText.endsWith('\n\n'));
  }
  f.c.openCurlImportModal();
  for (const text of ['', 'echo hello', "curl https://example.com/synthetic -H 'missing colon'",
    'curl https://example.com/synthetic --data-raw', 'curl https://example.com/synthetic --http3',
    'curl https://example.com/synthetic --data @fixture.txt']) {
    f.importText(text);
    assert.equal(f.state.replayTabs.length, 0);
    assert.equal(f.modal.classList.contains('hidden'), false);
    assert.equal(f.toasts.at(-1)[1], 'error');
  }
});

for (const option of ["-H 'X-Empty;'", "-H'X-Empty;'", "--header 'X-Empty;'", "--header='X-Empty;'"]) {
  test(`documented empty header form survives Import callback (${option})`, () => {
    const f = fixture(); f.c.openCurlImportModal();
    f.importText(`curl https://example.com/synthetic ${option} -H 'X-Note: first' -H 'x-empty;' --json '{}' -H 'Content-Type;'`);
    assert.equal(f.state.replayTabs.length, 1, f.toasts.at(-1)?.[0]);
    const request = f.state.replayTabs[0].baseRequest;
    assert.deepEqual(headers(request, 'x-empty'), ['', '']);
    assert.deepEqual(headers(request, 'x-note'), ['first']);
    assert.deepEqual(headers(request, 'content-type'), ['']);
    assert.deepEqual(headers(request, 'accept'), ['application/json']);
    assert.match(f.state.replayTabs[0].requestText, /X-Empty: \nX-Note: first\nx-empty: /);
    assert.equal(f.modal.classList.contains('hidden'), true);
  });
}

// curl leaves out what it would add itself; Sniper adds the same for a body.
test('a header with a colon and no value takes the default away, and Host stays', () => {
  const { c } = fixture();
  const url = 'curl https://example.com/synthetic';
  assert.deepEqual(headers(parsed(c, `${url} -d a=1 -H 'Content-Type:' -H 'Expect:'`), 'content-type'), []);
  assert.equal(parsed(c, `${url} -d a=1 -H 'Expect:'`).headers.some(h => h.name === 'Expect'), false);
  const json = parsed(c, `${url} --json '{}' --header='Content-Type:' -H 'Accept: '`);
  assert.deepEqual([headers(json, 'content-type'), headers(json, 'accept')], [[], []]);
  const f = fixture(); f.c.openCurlImportModal();
  f.importText(`${url} -H 'Host:'`);
  assert.equal(f.state.replayTabs.length, 0);
  assert.match(f.toasts.at(-1)?.[0] || '', /Host/);
});

// Each of these was imported as another request, without a word.
test('joined short options are read as curl reads them', () => {
  const { c } = fixture();
  const at = 'https://example.com/item/1';
  for (const [command, method, body] of [
    [`-sXDELETE ${at}`, 'DELETE', ''], [`${at} -sX DELETE`, 'DELETE', ''], [`-skX POST ${at}`, 'POST', ''],
    [`${at} -sd a=1`, 'POST', 'a=1'], [`${at} -sSLda=1`, 'POST', 'a=1'], [`-isI ${at}`, 'HEAD', ''],
  ]) {
    const result = parsed(c, `curl ${command}`);
    assert.deepEqual([result.method, result.path, result.body, result.notice], [method, '/item/1', body, ''], command);
  }
  assert.deepEqual(headers(parsed(c, `curl ${at} -sH '-X: 1'`), '-x'), ['1'], 'a value is not read as options');
});

test('options that curl puts in the request are imported, and the rest are named', () => {
  const { c } = fixture();
  const at = 'https://example.com/me';
  assert.equal(parsed(c, `curl ${at} --data-ascii a=1`).body, 'a=1');
  assert.deepEqual(headers(parsed(c, `curl ${at} --oauth2-bearer TOKEN`), 'authorization'), ['Bearer TOKEN']);
  assert.deepEqual(headers(parsed(c, `curl ${at} -r 0-9`), 'range'), ['bytes=0-9']);
  const quiet = parsed(c, `curl -w '%{http_code}' -x '' -D - --retry 3 --noproxy '*' --max-time 5 -4 --fail ${at}`);
  assert.deepEqual([quiet.path, quiet.notice], ['/me', '']);
  const named = parsed(c, `curl --digest -K settings.txt ${at} --brand-new -b cookies.txt https://example.com/other`);
  assert.equal(named.path, '/me');
  assert.deepEqual(headers(named, 'cookie'), []);
  assert.equal(named.notice, 'Not imported: --digest, -K, --brand-new, -b cookies.txt, https://example.com/other');
  const first = parsed(c, `curl ${at} --next -X DELETE https://example.com/other`);
  assert.deepEqual([first.method, first.path, first.notice], ['GET', '/me', 'Not imported: --next']);
});

test('a sign-in comes from the URL too, and an own Authorization header wins', () => {
  const { c } = fixture();
  const basic = text => [`Basic ${Buffer.from(text).toString('base64')}`];
  assert.deepEqual(headers(parsed(c, "curl 'https://us%40er:pa%20ss@example.com/x'"), 'authorization'), basic('us@er:pa ss'));
  assert.equal(parsed(c, "curl 'https://user:pass@example.com/x'").host, 'example.com');
  assert.deepEqual(headers(parsed(c, "curl -u a:b -u c:d 'https://e:f@example.com/x'"), 'authorization'), basic('c:d'));
  assert.deepEqual(headers(parsed(c, "curl -u 'é:b' https://example.com/x"), 'authorization'), basic('é:b'));
  assert.deepEqual(headers(parsed(c, "curl -u a:b https://example.com/x -H 'authorization: mine'"), 'authorization'), ['mine']);
});

test('the URL keeps the characters that curl sends as they are', () => {
  const { c } = fixture();
  for (const [url, path] of [
    [`https://example.com/item?id=1'<">`, `/item?id=1'<">`], ['https://example.com/a\\b', '/a\\b'],
    ['https://example.com/a/../b/./c?next=/../d', '/b/c?next=/../d'], ['https://example.com/a/%2e%2E/', '/'],
    ['https://example.com/a/..', '/'], ['https://example.com', '/'], ['https://example.com/한 글', '/%ED%95%9C%20%EA%B8%80'],
  ]) assert.equal(parsed(c, `curl ${c.shellQuote(url)}`).path, path, url);
  const bare = parsed(c, 'curl localhost:8080/x');
  assert.deepEqual([bare.scheme, bare.host, bare.path], ['http', 'localhost:8080', '/x'], 'curl takes http without a scheme');
});

test('empty-field support does not accept malformed or file-backed header arguments', () => {
  const f = fixture();
  for (const value of [';', 'missing header;', 'X-Empty;extra;', '@fixture.txt', 'missing colon']) {
    assert.ok(f.c.parseCurlCommand(`curl https://example.com/synthetic -H '${value}'`).error);
  }
});

// curl -F, as curl's tool_formparse.c reads it. Sniper does not read local
// files, so a part whose contents come from one is left empty and named.
const plain = value => JSON.parse(JSON.stringify(value));

test('-F imports the multipart body curl sends, with file parts left empty', () => {
  const f = fixture(); f.c.openCurlImportModal();
  f.importText(`curl https://example.com/upload -F name=John -F 'photo=@fixtures/me.png' --form-string 'note=@kept;type=x' -F 'we"ird=v;filename=a"b.txt'`);
  assert.equal(f.state.replayTabs.length, 1, f.toasts.at(-1)?.[0]);
  const request = f.state.replayTabs[0].baseRequest;
  const boundary = /^multipart\/form-data; boundary=(-{24}[0-9a-f]{16})$/.exec(headers(request, 'content-type')[0])?.[1];
  assert.ok(boundary, headers(request, 'content-type')[0]);
  const body = [
    `--${boundary}`, 'Content-Disposition: form-data; name="name"', '', 'John',
    `--${boundary}`, 'Content-Disposition: form-data; name="photo"; filename="me.png"', 'Content-Type: image/png', '', '',
    `--${boundary}`, 'Content-Disposition: form-data; name="note"', '', '@kept;type=x',
    `--${boundary}`, 'Content-Disposition: form-data; name="we%22ird"; filename="a%22b.txt"', 'Content-Type: text/plain', '', 'v',
    `--${boundary}--`, '',
  ].join('\r\n');
  assert.equal(request.method, 'POST');
  assert.equal(request.body, body);
  assert.ok(f.state.replayTabs[0].requestText.endsWith(`\n\n${body}`));
  assert.deepEqual(plain(f.toasts.at(-1)), ['File contents are not imported; these parts are empty: fixtures/me.png', 'warning', 6000]);
});

test('-F parameters, quoting and file fields follow curl', () => {
  const { c } = fixture();
  const field = (value, literal) => { const result = plain(c.parseCurlFormField(value, literal)); assert.ok(!result.error, result.error); return result; };
  const part = (name, rest) => ({ name, content: '', file: '', filename: null, type: '', headers: [], ...rest });
  assert.deepEqual(field('a=@dir/x.JPG'), part('a', { file: 'dir/x.JPG', filename: 'x.JPG', type: 'image/jpeg' }));
  assert.deepEqual(field('a=@x'), part('a', { file: 'x', filename: 'x', type: 'application/octet-stream' }));
  assert.deepEqual(field('a=@x.bin;filename="b;c.png"'), part('a', { file: 'x.bin', filename: 'b;c.png', type: 'image/png' }));
  assert.deepEqual(field('a=@x;type=text/plain; charset=utf-8 ;filename=y'),
    part('a', { file: 'x', filename: 'y', type: 'text/plain; charset=utf-8' }));
  assert.deepEqual(field('a=@x;type=text/plain ;filename=y'),
    part('a', { file: 'x', filename: 'y', type: 'text/plain' }));
  assert.deepEqual(field('a=@x;type="application/json";filename=y'),
    part('a', { file: 'x', filename: 'y', type: 'application/json' }));
  assert.deepEqual(field('a=@x;filename='), part('a', { file: 'x', filename: null, type: 'application/octet-stream' }));
  // curl drops a guessed text/plain from a part without a file name.
  assert.deepEqual(field('a=<notes.txt;filename=ignored'), part('a', { file: 'notes.txt' }));
  assert.deepEqual(field('a=<page.html'), part('a', { file: 'page.html', type: 'text/html' }));
  assert.deepEqual(field('a=@-'), part('a', { file: '-', filename: '-' }), 'standard input has no type');
  // A Content-Type given in headers= is the part's type, unless type= names one.
  assert.deepEqual(field('a=v;headers="Content-Type: text/x";headers="X-One: 1"'),
    part('a', { content: 'v', type: 'text/x', headers: ['X-One: 1'] }));
  assert.deepEqual(field('a=v;type=text/y;headers="content-type: text/x"'), part('a', { content: 'v', type: 'text/y' }));
  assert.deepEqual(field('a=)'), part('a', { content: ')' }));
  assert.deepEqual(field('a= "say \\"hi\\"; ok" ;type=text/x'), part('a', { content: 'say "hi"; ok', type: 'text/x' }));
  assert.deepEqual(field('a=  spaced  ;headers="X-One: 1";headers=X-Two: 2;unknown=1'),
    part('a', { content: 'spaced', headers: ['X-One: 1', 'X-Two: 2'] }));
  assert.deepEqual(field('a=v;filename=r.txt'), part('a', { content: 'v', filename: 'r.txt', type: 'text/plain' }));
  assert.deepEqual(field('=v'), part('', { content: 'v' }));
  assert.deepEqual(field('a=@x;type=y', true), part('a', { content: '@x;type=y' }));
  for (const value of ['novalue', 'a=@x,y', 'a=v;encoder=base64', 'a=@x;type=text/plain ;encoder=base64', 'a=v;headers=@h.txt', 'a=v;headers= @h.txt', 'a=(', '=)']) {
    assert.ok(c.parseCurlFormField(value).error, value);
  }
});

test('-F sets POST unless a method is given, keeps a given Content-Type and refuses -d', () => {
  const { c } = fixture();
  assert.equal(parsed(c, 'curl https://example.com/upload -X PUT -F a=b').method, 'PUT');
  assert.equal(parsed(c, 'curl https://example.com/upload -G -F a=b').method, 'POST', '-G only moves -d data');
  const mixed = parsed(c, "curl https://example.com/upload -H 'Content-Type: multipart/mixed' -F a=b");
  assert.match(headers(mixed, 'content-type').join('|'), /^multipart\/mixed; boundary=-{24}[0-9a-f]{16}$/);
  assert.equal(parsed(c, 'curl https://example.com/upload -F a=b').notice, '');
  assert.ok(c.parseCurlCommand('curl https://example.com/upload -d x=1 -F a=b').error);
  assert.ok(c.parseCurlCommand('curl https://example.com/upload -I -F a=b').error, 'curl refuses HEAD with a form');
});

test('credentials in the URL with a bare % are taken as curl takes them', () => {
  const { c } = fixture();
  const basic = (command) => atob(headers(parsed(c, command), 'authorization')[0].split(' ')[1]);
  assert.equal(basic("curl 'https://user:50%off@example.com/'"), 'user:50%off');
  assert.equal(basic("curl 'https://user:a%40b%zz@example.com/'"), 'user:a@b%zz');
});

test('a second URL is named, whichever way the two are given', () => {
  const { c } = fixture();
  for (const command of ['curl https://example.com/a --url https://example.com/b', 'curl --url https://example.com/a --url https://example.com/b', 'curl https://example.com/a https://example.com/b']) {
    const result = parsed(c, command);
    assert.equal(result.path, '/a', command);
    assert.match(result.notice, /https:\/\/example\.com\/b/, command);
  }
});

// curl writes the chunks itself, and Replay sends the body as it stands.
test('a chunked body is imported with its length, since its chunks are none of the command', () => {
  const { c } = fixture();
  const command = (more) => `curl -H 'Transfer-Encoding: chunked' ${more} https://example.com/x`;
  const sent = parsed(c, command("-d 'h\u00e9llo'"));
  assert.deepEqual(headers(sent, 'transfer-encoding'), []);
  assert.deepEqual(headers(sent, 'content-length'), ['6']);
  assert.match(sent.requestText, /\nContent-Length: 6\n[^]*\n\nh\u00e9llo$/);
  assert.deepEqual(headers(parsed(c, command("-H 'Content-Length: 5' -d hello")), 'content-length'), ['5']);
  // Without a body, or in another coding, it is what the command is about.
  assert.deepEqual(headers(parsed(c, command('')), 'transfer-encoding'), ['chunked']);
  const other = parsed(c, "curl -H 'Transfer-Encoding: xchunked' -d hello https://example.com/x");
  assert.deepEqual(headers(other, 'transfer-encoding'), ['xchunked']);
});
