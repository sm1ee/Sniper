// Passive packet/viewer contracts. Synthetic example.com values only; no bootstrap,
// network, clipboard, browser, file-body read, decoder or request execution.
const assert = require("node:assert/strict");
const test = require("node:test");
const fs = require("node:fs"), vm = require("node:vm");
const { loadFunctions, appSource } = require("./frontend-test-helpers.cjs");
const mapSource = fs.readFileSync(require("node:path").join(__dirname, "../web/service-map.js"), "utf8");
const sandbox = vm.createContext({ URL, URLSearchParams, TextEncoder, TextDecoder, AbortController, console });
vm.runInContext(mapSource, sandbox);
const map = sandbox.SniperServiceMap;
const S = "11111111-1111-4111-8111-111111111111", R = "22222222-2222-4222-8222-222222222222";
const E = `v1.${S}.33333333-3333-4333-8333-333333333333.9007199254740993.44444444-4444-4444-8444-444444444444.${R}`;
function message(side = "request", extra = {}) { return { method: side === "request" ? "POST" : null, scheme: side === "request" ? "https" : null,
  authority: side === "request" ? "example.com" : null, path: side === "request" ? "/one?x=1&x=2" : null,
  http_version: "HTTP/1.1", status_code: side === "response" ? 200 : null,
  headers: side === "request" ? [{ name:"Host",value:"example.com" },{name:"Content-Length",value:"2"},{name:"Cookie",value:"a=1"},{name:"Cookie",value:"b=2"}]
    : [{ name:"Server",value:"nginx/1.2" },{name:"Server",value:"nginx/1.2"}],
  body: { available:true, reason:null, body_preview:"ok", body_encoding:"utf8", body_size:2, decoded_body_size:null, preview_truncated:false, content_decoded:false, content_type:"text/plain" }, ...extra }; }
function packet(extra = {}) { return { schema_version:1, session_id:S, evidence_id:E, variant:"current", available:true,status:"available",reason:null,
 source:{record_id:R,sequence:"9007199254740993",started_at:"2026-10-26T00:00:00Z"}, originals:{request:true,response:true},limits:{packet_bytes:2097152,serialized_row_bytes:2097152},
 request:{status:"retained",message:message()},response:{status:"retained",message:message("response")},...extra }; }
function app() { return loadFunctions(["packetDisplayText", "buildPacketMessagePresentation", "packetUtf8Span", "packetEvidenceRanges", "packetRequestForAction", "packetRequestTarget", "normalizeReplayHttpVersion", "headerNameEquals", "validateRawHttpBodyFraming", "httpRequestAuthoritiesEquivalent", "normalizeHttpRequestAuthority"], {TextEncoder,TextDecoder,URL,SniperServiceMap:map}); }
const plain = value => JSON.parse(JSON.stringify(value));
test("packet adapter binds exact source and retains the large sequence string",()=> { const value=map.normalizePacket(packet(),{sessionId:S,evidenceId:E,variant:"current",recordId:R,sequence:"9007199254740993"}); assert.equal(value.source.sequence,"9007199254740993"); });
for (const [field,value] of [["session_id","other"],["evidence_id","other"],["variant","original"],["schema_version",2]]) test(`packet adapter rejects changed ${field}`,()=> { assert.equal(typeof map.normalizePacket,"function"); assert.throws(()=>map.normalizePacket(packet({[field]:value}),{sessionId:S,evidenceId:E,variant:"current",recordId:R,sequence:"9007199254740993"})); });
test("display preserves duplicate header order without adding or merging",()=> { const a=app(), m=message(); const out=a.buildPacketMessagePresentation(m,"request"); assert.equal(out.text,"POST /one?x=1&x=2 HTTP/1.1\nHost: example.com\nContent-Length: 2\nCookie: a=1\nCookie: b=2\n\nok"); assert.deepEqual(plain(m.headers),plain(message().headers)); });
test("missing original start line is unavailable, not fabricated from current",()=> { const out=app().buildPacketMessagePresentation(message("request",{method:null,scheme:null,authority:null,path:null,http_version:null}),"request"); assert.match(out.notice,/start line not retained/i); assert.doesNotMatch(out.text,/start line not retained/i); assert.doesNotMatch(out.text,/GET|HTTP\/1\.1|example\.com\//); });
test("truncation and unavailable-body notices are outside copied packet text",()=> { const a=app(),m=message(); m.body.preview_truncated=true; const out=a.buildPacketMessagePresentation(m,"request"); assert.match(out.notice,/incomplete/); assert.ok(out.text.endsWith("ok")); assert.doesNotMatch(out.text,/truncated/); m.body.available=false;m.body.body_preview=null;m.body.reason="body_identity_unverifiable";const missing=a.buildPacketMessagePresentation(m,"request");assert.match(missing.notice,/unavailable/i);assert.doesNotMatch(missing.text,/\n\nok$/); });
test("UTF8 spans map through CRLF and astral characters without matching a duplicate header",()=> { const a=app(),m=message("response");m.headers=[{name:"Server",value:"nginx/1.2"},{name:"Server",value:"é😀\r\nnginx/1.2"}];const out=a.buildPacketMessagePresentation(m,"response");const start=new TextEncoder().encode("é😀\r\n").length;const ranges=a.packetEvidenceRanges(m,[{product_id:"nginx",header_name:"server",header_index:1,offset_basis:"retained_header_value_utf8",product_span:{start,end:start+5},version_span:{start:start+6,end:start+9},reported_version:"1.2"}],out);assert.equal(ranges.length,2);assert.equal(out.text.slice(ranges[0].from,ranges[0].to),"nginx");assert.ok(ranges[0].from>out.text.indexOf("é😀")); });
for(const [id,literal] of [["microsoft_iis","mIcRoSoFt-IiS"],["gunicorn","gUnIcOrN"]]) test(`catalog source literal, not display label: ${id}`,()=> { const a=app(),m=message("response");m.headers=[{name:"SERVER",value:literal+"/1.2"}];const out=a.buildPacketMessagePresentation(m,"response");const ranges=a.packetEvidenceRanges(m,[{product_id:id,header_name:"server",header_index:0,offset_basis:"retained_header_value_utf8",product_span:{start:0,end:literal.length},version_span:{start:literal.length+1,end:literal.length+4},reported_version:"1.2"}],out);assert.equal(ranges.length,2); });
for (const kind of ["unknown product","split unicode","out of range","wrong header","wrong product","wrong version"]) test(`invalid evidence is unmarked: ${kind}`,()=>{const a=app(),m=message("response");m.headers=[{name:"Server",value:"é nginx/1.2"}];const observation={product_id:"nginx",header_name:"server",header_index:0,offset_basis:"retained_header_value_utf8",product_span:{start:3,end:8},version_span:{start:9,end:12},reported_version:"1.2"};if(kind==="unknown product")observation.product_id="not_catalog";if(kind==="split unicode")observation.product_span={start:1,end:6};if(kind==="out of range")observation.product_span.end=999;if(kind==="wrong header")observation.header_name="x-powered-by";if(kind==="wrong product")observation.product_id="caddy";if(kind==="wrong version")observation.reported_version="9.9";assert.equal(a.packetEvidenceRanges(m,[observation],a.buildPacketMessagePresentation(m,"response")).length,0);});
test("complete action snapshot retains all ordered headers and body without edits",()=> { const m=message(), before=JSON.stringify(m),result=app().packetRequestForAction(m); assert.equal(result.reason,""); assert.deepEqual(plain(result.request.headers),plain(m.headers));assert.equal(result.request.body,"ok");assert.equal(JSON.stringify(m),before); });
for (const kind of ["missing method","missing target","missing protocol","truncated","unavailable","binary","decoded","bad framing","transfer encoding","credentials"]) test(`request handoff refuses ${kind} without repair`,()=> {const m=message();if(kind==="missing method")m.method=null;if(kind==="missing target")m.authority=null;if(kind==="missing protocol")m.http_version=null;if(kind==="truncated")m.body.preview_truncated=true;if(kind==="unavailable")m.body.available=false;if(kind==="binary")m.body.body_encoding="base64";if(kind==="decoded")m.body.content_decoded=true;if(kind==="bad framing")m.headers[1].value="99";if(kind==="transfer encoding")m.headers.push({name:"Transfer-Encoding",value:"chunked"});if(kind==="credentials")m.authority="user@example.com";const before=JSON.stringify(m);const result=app().packetRequestForAction(m);assert.equal(result.request,null);assert.ok(result.reason);assert.equal(JSON.stringify(m),before);});
test("actual packet viewer controller is shared with History, not a Map-only renderer",()=> { assert.match(appSource,/function createPacketViewerController\(/);assert.match(appSource,/historyPacketViewer\s*=\s*createPacketViewerController\(/);assert.match(appSource,/function mountServiceMapPacketViewer\(/); });
test("typed packet menu never calls a UUID target loader",()=> {const match=appSource.match(/^(?:async )?function runPacketMenuAction\([^]*?^\}/m);assert.ok(match);assert.doesNotMatch(match[0],/loadTransactionRecordById|loadMenuTargetRecord|createTransactionRecordMenuTarget/);assert.match(match[0],/sourceTransactionId:\s*null/);});
test("Details replaces Evidence visible tab and avoids default inspection wall",()=> {assert.match(mapSource,/>Details<\/button>/);assert.match(mapSource,/data-service-packet/);assert.doesNotMatch(mapSource.match(/function evidenceMarkup\(origin\)[^]*?\n    function replaceDetail/)?.[0]||"",/Verified retained source/);});

// Canonical transport shape is independent from narrower HTTP action eligibility.
const owner = {sessionId:S,evidenceId:E,variant:'current',recordId:R,sequence:'9007199254740993'};
for (const status of [0,99,1000,65535,null]) test(`packet retains nullable-u16 status ${status}`,()=>{const p=packet();p.response.message.status_code=status;assert.equal(map.normalizePacket(p,owner).response.message.status_code,status);});
for (const [name,change] of [
 ['missing current request',p=>p.request={status:'not_retained',message:null}],
 ['request status',p=>p.request.message.status_code=200],
 ['response method',p=>p.response.message.method='GET'],
 ['response path',p=>p.response.message.path='/other'],
 ['response scheme',p=>p.response.message.scheme='https'],
 ['response authority',p=>p.response.message.authority='example.com'],
 ['negative status',p=>p.response.message.status_code=-1],['out-of-u16 status',p=>p.response.message.status_code=65536],
 ['extra limits field',p=>p.limits.extra=true],['extra body field',p=>p.request.message.body.extra=true],
]) test(`packet rejects noncanonical ${name}`,()=>{const p=packet();change(p);assert.throws(()=>map.normalizePacket(p,owner));});
for(const side of ['request','response']) test(`original ${side} presence must match its retained flag`,()=>{const p=packet({variant:'original'});for(const part of [p.request,p.response])for(const key of ['scheme','authority','http_version','status_code'])part.message[key]=null;p.originals[side]=false;assert.throws(()=>map.normalizePacket(p,{...owner,variant:'original'}));p[side]={status:'not_retained',message:null};assert.equal(map.normalizePacket(p,{...owner,variant:'original'})[side].message,null);});
test('verified packet menu snapshot is deeply immutable',()=>{const p=map.normalizePacket(packet(),owner);assert.ok(Object.isFrozen(p));assert.ok(Object.isFrozen(p.request.message.headers[0]));assert.ok(Object.isFrozen(p.request.message.body));});
for(const version of ['HTTP/3','HTTP/3.0','unknown','1.1',' HTTP/1.1','http/1.1'])test(`unsupported ${version} stays displayable and URL-copyable but cannot become Auto`,()=>{const m=message('request',{http_version:version}),a=app();assert.match(a.buildPacketMessagePresentation(m,'request').text,new RegExp(version));assert.ok(a.packetRequestTarget(m));assert.equal(a.packetRequestForAction(m).request,null);});
for(const [name,change] of [
 ['method CRLF',m=>m.method='GET\r\nX: bad'],['authority NUL',m=>m.authority='example.com\0'],['authority newline',m=>m.authority='example.com\n'],
 ['path CRLF',m=>m.path='/one\r\nX: bad'],['header-name control',m=>m.headers[0].name='Ho\tst'],
 ['header-value CRLF',m=>m.headers[2].value='a=1\r\nX: bad'],['header-value vertical tab',m=>m.headers[2].value='a=1\v'],['header-value DEL',m=>m.headers[2].value='a=1\x7f'],
])test(`literal request admission refuses ${name} without normalizing`,()=>{const m=message();change(m);const before=JSON.stringify(m);assert.equal(app().packetRequestForAction(m).request,null);assert.equal(JSON.stringify(m),before);});
test('ordinary HTAB field value and encoded duplicate query fields are retained unchanged',()=>{const m=message();m.headers.push({name:'X-Example',value:'one\ttwo'});m.path='/one?a=%2F&a=%0A';const out=app().packetRequestForAction(m);assert.equal(out.reason,'');assert.equal(out.request.path,m.path);assert.deepEqual(plain(out.request.headers),m.headers);});
test("a page that is not clean UTF-8 is text in the Map as it is in History", () => {
  const a = app(), page = (type, bytes) => message("response", { body: { ...message("response").body, content_type: type, body_encoding: "base64", body_preview: Buffer.from(bytes).toString("base64") } });
  const korean = page("text/html; charset=euc-kr", [0xc7, 0xd1, 0xb1, 0xdb]);
  assert.match(a.buildPacketMessagePresentation(korean, "response").text, /\n\n한글$/);
  assert.doesNotMatch(a.buildPacketMessagePresentation(korean, "response").notice, /Binary/);
  assert.match(a.buildPacketMessagePresentation(page("application/pdf", [0x25, 0xff]), "response").notice, /Binary preview/);
  const reason = loadFunctions(["packetActionReason", "readableMessage"], { base64ToBytes: (text) => Uint8Array.from(Buffer.from(text, "base64")), TextDecoder });
  const target = (value) => ({ isCurrent: () => true, packet: { response: { message: value } } });
  assert.equal(reason.packetActionReason(target(korean), "copy-response-body"), "");
  assert.match(reason.packetActionReason(target(page("application/pdf", [0x25, 0xff])), "copy-response-body"), /cannot be copied as text/);
});
