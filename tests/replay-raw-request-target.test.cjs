const assert = require('node:assert/strict');
const test = require('node:test');
const { loadFunctions } = require('./frontend-test-helpers.cjs');

const context = loadFunctions([
  'parseEditableRawRequest', 'buildEditableRawRequest', 'splitRawHttpMessage', 'parseReplayHttpVersionToken',
  'normalizeReplayHttpVersion', 'headerValue', 'headerNameEquals', 'normalizedHeaders',
  'editableRequestBodyLength', 'validateRawHttpBodyFraming', 'replayHttpVersionFromText', 'rawRequestWithContentLength',
  'httpRequestAuthoritiesEquivalent', 'normalizeHttpRequestAuthority',
  'authorityToTargetState', 'stripIpv6Brackets', 'normalizePortValue', 'defaultHttpPortForScheme',
], { URL, TextEncoder, document: { getElementById: () => null } });

function parse(target, host = '', method = 'GET') {
  return context.parseEditableRawRequest(
    `${method} ${target} HTTP/1.1${host ? `\r\nHost: ${host}` : ''}\r\n\r\n`,
    { scheme: 'https', host: 'fallback.example.com' },
  );
}

for (const path of [
  '/a/../b', '/a/./b', '/a/%2e%2e/b', '/a/%2E./b', '/a/.%2e/b', '/%2e/a',
  '//other.example.com/a/../b', '/a///b//', '/?', '/a/../b?', '/a#b', '/a b  c', ' /a', '/a ',
  '/%2f/%2F/%41/%7e?q=%2f&next=../x&empty=', '/a?x=/../b&x=2', '/a@b?q=user@example.com', 'a', '@b',
]) {
  test(`a target is kept as written ${path}`, () => {
    const origin = parse(path, 'example.com');
    assert.equal(origin.path, path);
    assert.equal(origin.host, 'example.com');
  });
}

// A whole URL goes out in the request line, and says where to connect.
for (const [target, scheme, host] of [
  ['http://EXAMPLE.com:80', 'http', 'example.com'],
  ['HTTPS://EXAMPLE.COM:443?', 'https', 'example.com'],
  ['http://example.com:8080?x=1', 'http', 'example.com:8080'],
  ['https://[::1]:8443/a/../b', 'https', '[::1]:8443'],
  ['http://user:pass@example.com/a/%2e%2e/b#c', 'http', 'example.com'],
]) {
  test(`a whole URL is kept and gives scheme and host: ${target}`, () => {
    const result = parse(target);
    assert.deepEqual([result.path, result.scheme, result.host], [target, scheme, host]);
  });
}

test('Host says where to connect when it names another server than the URL', () => {
  for (const host of ['other.example.com', 'example.com:8443']) {
    const result = parse('http://example.com/a', host);
    assert.deepEqual([result.path, result.scheme, result.host], ['http://example.com/a', 'https', host]);
  }
  const same = parse('http://EXAMPLE.com:80/a/../b', 'example.com');
  assert.deepEqual([same.path, same.scheme, same.host], ['http://EXAMPLE.com:80/a/../b', 'http', 'example.com']);
});

for (const target of ['https://', 'https://?x=1', 'https://example.com:abc/a', 'https://[::1/a']) {
  test(`a URL that names no server goes where the request went before: ${target}`, () => {
    const result = parse(target);
    assert.deepEqual([result.path, result.host], [target, 'fallback.example.com']);
  });
}

test('a Host that names no server is sent, and the request goes where it went before', () => {
  for (const host of ['example.com@other.example.com', 'a b', 'example.com:99999', 'example.com/x', '"<b>']) {
    const result = parse('/a', host);
    assert.equal(result.host, 'fallback.example.com', host);
    assert.equal(result.headers[0].value, host);
  }
  for (const host of ['§example.com§', '$payload$', '{{host}}.example.com']) assert.equal(parse('/a', host).host, host);
});

test('the head reads back as it was written', () => {
  const text = [
    'POST /a  b HTTP/1.1', 'x-b: 1', 'HOST: example.com', 'Host: other.example.com', 'X-Name : 2',
    'X-Empty: ', 'X-Spaced:   a  ', 'Content-Length: 3', 'content-length: +9',
    'Transfer-Encoding: xchunked', '', 'hello',
  ].join('\r\n');
  const request = context.parseEditableRawRequest(text, null);
  assert.equal(request.host, 'example.com');
  assert.equal(context.buildEditableRawRequest(request).replace(/\n/g, '\r\n'), text);
  assert.throws(() => context.parseEditableRawRequest('GET / HTTP/1.1\nHost: example.com\n: a', null), /Invalid header line/);
});

test('chunks typed in the editor end in CRLF, and those that came in keep their breaks', () => {
  const parseBody = (head, body) => context.parseEditableRawRequest(`POST /a HTTP/1.1\nHost: example.com\n${head}\n\n${body}`, null).body;
  assert.equal(parseBody('Transfer-Encoding: chunked', '5\nhello\n0\n\n'), '5\r\nhello\r\n0\r\n\r\n');
  assert.equal(parseBody('Transfer-Encoding : chunked', '0\n\nG'), '0\r\n\r\nG');
  assert.equal(parseBody('Transfer-Encoding: chunked', '5\r\nhel\no\r\n0\r\n\r\n'), '5\r\nhel\no\r\n0\r\n\r\n');
  assert.equal(parseBody('X-A: 1', 'a\nb'), 'a\nb');
  // In disguise, or with more behind them, they are chunks all the same.
  assert.equal(parseBody('Transfer-Encoding: xchunked', '5;a=b\nhello\n0\n\n'), '5;a=b\r\nhello\r\n0\r\n\r\n');
  assert.equal(parseBody('Transfer-Encoding: chunked', '0\n\nGET /x HTTP/1.1\n\n'), '0\r\n\r\nGET /x HTTP/1.1\r\n\r\n');
  // A position of the Fuzzer or a variable of Sequence can be the size.
  for (const size of ['§5§', '§§', '§0x5§', '$payload$', '{{size}}', '§5§;a=b']) {
    assert.equal(parseBody('Transfer-Encoding: chunked', `${size}\nhello\n0\n\n`), `${size}\r\nhello\r\n0\r\n\r\n`, size);
  }
  assert.equal(parseBody('Transfer-Encoding: chunked', '§5\nhello\n0§\n\n'), '§5\r\nhello\r\n0§\r\n\r\n');
  assert.equal(parseBody('Transfer-Encoding: chunked', '{"a": "§1§"}\nb'), '{"a": "§1§"}\nb');
  // What is none keeps its breaks, whatever the header says.
  for (const value of ['xchunked', 'identity', 'chunked']) {
    assert.equal(parseBody(`Transfer-Encoding: ${value}`, '{"a":1}\n{"b":2}\n'), '{"a":1}\n{"b":2}\n', value);
  }
});

test('* is a target, and CONNECT is none for Replay', () => {
  assert.equal(parse('*', 'example.com', 'OPTIONS').path, '*');
  assert.throws(() => parse('example.com:443', 'example.com', 'CONNECT'), /not supported by Replay/);
});

// The Fuzzer and Sequence ask the text for it.
test('the version is read after any target', () => {
  for (const target of ['/a b', '/a?t={{ token }}', '/?q=§hello world§', '/a', '/a HTTP/1.1 b']) {
    assert.equal(context.replayHttpVersionFromText(`GET ${target} HTTP/1.0\nHost: example.com`), 'HTTP/1.0', target);
  }
  for (const line of ['GET /a b', 'GET /a', 'GET HTTP/1.1']) assert.equal(context.replayHttpVersionFromText(line), '', line);
});

test('a length whose name has a blank keeps its value when the other is set', () => {
  const text = 'POST /a HTTP/1.1\nHost: example.com\nContent-Length: 3\nContent-Length : 99\n Content-Length: 98\n\nhello';
  const kept = text.replace('Length: 3', 'Length: 5');
  assert.equal(context.rawRequestWithContentLength(text, 5), kept);
});
