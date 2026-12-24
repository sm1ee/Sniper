// A field that the person chose goes into the body beside what was sent, and
// the rest of the body stays as it was, byte for byte.
const assert = require('node:assert/strict');
const test = require('node:test');
const { loadFunctions } = require('./frontend-test-helpers.cjs');

const { requestWithFields } = loadFunctions(['requestWithFields', 'headerValue', 'normalizedHeaders', 'headerNameEquals'], { TextEncoder, URLSearchParams });
const json = 'application/json';
const form = 'application/x-www-form-urlencoded';
// Each value is the text of it that the server gives.
const fields = [['is_admin', 'false'], ['plan', '"pro \\"x\\""']];

for (const [what, type, body, expected] of [
  ['JSON', json, '{"id": 12345678901234567890, "name": "A" }', '{"id": 12345678901234567890, "name": "A" ,"is_admin":false,"plan":"pro \\"x\\""}'],
  ['an empty object', json, '{}', '{"is_admin":false,"plan":"pro \\"x\\""}'],
  ['a wrapper', json, '{"user": {"name": "A"}}\n', '{"user": {"name": "A","is_admin":false,"plan":"pro \\"x\\""}}\n'],
  ['two objects', json, '{"user":{"name":"A"},"ship":{"to":"B"}}', '{"user":{"name":"A"},"ship":{"to":"B"},"is_admin":false,"plan":"pro \\"x\\""}'],
  ['a form', form, 'name=A', 'name=A&is_admin=false&plan=pro+%22x%22'],
  ['nothing', '', '', '{"is_admin":false,"plan":"pro \\"x\\""}'],
]) test(`the chosen fields go into ${what}`, () => {
  const headers = [{ name: 'Host', value: 'example.com' }, { name: 'content-length', value: String(body.length) }];
  if (type) headers.push({ name: 'Content-Type', value: `${type}; charset=utf-8` });
  const changed = requestWithFields({ headers, body, body_encoding: 'utf8' }, fields);
  assert.equal(changed.body, expected);
  const header = (name) => changed.headers.find((it) => it.name.toLowerCase() === name)?.value;
  assert.equal(header('content-length'), String(Buffer.byteLength(expected)));
  assert.equal(header('content-type'), type ? `${type}; charset=utf-8` : json);
});

// A server that looks for `role` beside `preferences` ignores it inside, and
// then seems to refuse it.
for (const [body, expected] of [
  ['{"preferences": {"theme":"dark"} }\n', '{"preferences": {"theme":"dark","beta":1} ,"role":"member"}\n'],
  ['{"preferences":{}}', '{"preferences":{"beta":1},"role":"member"}'],
  ['{"name":"A"}', '{"name":"A","role":"member","beta":1}'],
]) test(`a field goes where the answer has it: ${body.trim()}`, () => {
  const request = { headers: [{ name: 'Content-Type', value: json }], body, body_encoding: 'utf8' };
  assert.equal(requestWithFields(request, [['role', '"member"', true], ['beta', '1', false]]).body, expected);
});

// Written by JavaScript it is 1766580123456789000, an ID that nobody has.
test('a number that JavaScript cannot hold goes in digit for digit', () => {
  const owner = [['owner', '{"id":1766580123456789013}'], ['org', '9007199254740993'], ['rate', '1.0']];
  for (const [type, body, expected] of [
    [json, '{"name":"A"}', '{"name":"A","owner":{"id":1766580123456789013},"org":9007199254740993,"rate":1.0}'],
    [form, 'name=A', `name=A&owner=${encodeURIComponent('{"id":1766580123456789013}')}&org=9007199254740993&rate=1.0`],
  ]) {
    const request = { headers: [{ name: 'Content-Type', value: type }], body, body_encoding: 'utf8' };
    assert.equal(requestWithFields(request, owner).body, expected);
  }
});

for (const [what, request] of [
  ['a file', { headers: [{ name: 'content-type', value: 'multipart/form-data; boundary=a' }], body: '--a', body_encoding: 'utf8' }],
  ['bytes', { headers: [{ name: 'content-type', value: json }], body: 'AAA=', body_encoding: 'base64' }],
  ['a list', { headers: [{ name: 'content-type', value: json }], body: '[{"a":1}]', body_encoding: 'utf8' }],
  ['a part of a body', { headers: [{ name: 'content-type', value: json }], body: '{"a":1}', body_encoding: 'utf8', preview_truncated: true }],
]) test(`a body of ${what} takes none`, () => {
  assert.throws(() => requestWithFields(request, fields), /JSON or a form/);
});
