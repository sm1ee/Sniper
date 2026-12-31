const test = require("node:test");
const assert = require("node:assert/strict");
const tcp = require("../web/tcp-capture.js");
test("listener validates ports and host without coercion", () => {
  assert.deepEqual(tcp.validateSettings("9000", " 127.0.0.1 ", "9100"), {local_port:9000,target_host:"127.0.0.1",target_port:9100});
  for (const value of ["", "1e3", "3.5", "-1", "65536", "0"]) assert.throws(() => tcp.validateSettings(value, "example.com", "80"));
  for (const host of ["", "http://example.com", "a b", "a\0b", "a@b"]) assert.throws(() => tcp.validateSettings("9000", host, "80"));
});
test("binary concatenation is directional, byte exact and offset checked", () => {
  const chunk = (direction, offset, bytes) => ({direction,offset,data_base64:Buffer.from(bytes).toString("base64")});
  const record = {chunks:[chunk("client_to_server",0,[0,255]), chunk("server_to_client",0,[12]), chunk("client_to_server",2,[195,169])]};
  assert.deepEqual([...tcp.streamBytes(record,"client_to_server")],[0,255,195,169]);
  assert.deepEqual([...tcp.streamBytes(record,"server_to_client")],[12]);
  record.chunks[2].offset = 3;
  assert.throws(() => tcp.streamBytes(record,"client_to_server"), /Missing bytes/);
});
test("Hex shows original bytes; text is clearly a lossy display projection", () => {
  const bytes = Uint8Array.from([0,255,60,62,27,10]);
  assert.match(tcp.formatHex(bytes),/00 ff 3c 3e 1b 0a/);
  assert.equal(tcp.formatText(bytes),"\\x00�<>\\x1b\n");
});
// A fake node's textContent is its own text only, so the stream is read
// through its children, as the DOM's textContent would join them.
const shown = node => [node.textContent, ...node.children.map(shown)].join("");
function fixture(options = {}) {
  const nodes = new Map(), requests = [], focusCalls = [], documentListeners = {};
  function node() {
    return { value:"", children:[], dataset:{}, listeners:{}, textContent:"", disabled:false,
      classList:{toggle(name,on){this[name]=on}}, setAttribute(){}, addEventListener(e,fn){this.listeners[e]=fn},
      append(...n){this.children.push(...n)}, replaceChildren(){this.children=[]},querySelectorAll(){return []},
      focus(options){focusCalls.push(options); document.activeElement = this}};
  }
  const document = {getElementById(id){if(!nodes.has(id))nodes.set(id,node());return nodes.get(id)}, createElement:node, addEventListener(type,fn){documentListeners[type]=fn}};
  let session = "a";
  document.getElementById("tcpDirection").value="client_to_server";
  const controller = tcp.createController({document,sessionId:()=>session,readPath:(p,s)=>p+"?session_id="+s,writePath:(p,s)=>p+"?session_id="+s+"&expected_active_session_id="+s,
    request(path,options){let resolve,reject;const promise=new Promise((r,j)=>{resolve=r;reject=j});requests.push({path,options,reject,resolve(data,status=200){resolve({ok:status===200,status,json:async()=>data,text:async()=>typeof data === "string" ? data : JSON.stringify(data)})}});return promise},openSettings(){},...options});
  return {controller,nodes,requests,document,focusCalls,session(id){session=id},get: id=>document.getElementById(id), keydown: event => documentListeners.keydown?.({preventDefault(){}, ...event})};
}
const status = {enabled:false,listeners:[],history_count:0,history_limit:256};
const listener = (id, port, extra = {}) => ({id, enabled:true, running:true, settings:{local_port:port,target_host:"127.0.0.1",target_port:9100}, ...extra});
const tick = () => new Promise(r=>setImmediate(r));
test("poll deduplicates and session reset rejects old responses", async () => {
  const f=fixture(), pending=f.controller.refresh(); f.controller.refresh();
  assert.equal(f.requests.length,2);
  f.session("b");f.controller.reset();
  f.requests[0].resolve({...status,enabled:true,listeners:[listener("l1",9999)]});
  f.requests[1].resolve([{id:"old"}]);await pending;
  assert.equal(f.get("tcpListenerStatus").textContent,"Unavailable");
  assert.equal(f.get("tcpHistoryRows").children.length,1);
  const next=f.controller.refresh(); assert.match(f.requests[2].path,/session_id=b/);
  f.requests[2].resolve(status);f.requests[3].resolve([]);await next;
  assert.equal(f.get("tcpAddListener").disabled,false);
});
test("selection races cannot replace the newer stream",async()=>{
  const f=fixture(), first=f.controller.select("first"), second=f.controller.select("second");
  f.requests[1].resolve({id:"second",target:"second",status:"closed",durable:true,chunks:[]});await second;
  f.requests[0].resolve({id:"first",target:"first",status:"closed",chunks:[]});await first;
  assert.equal(f.get("tcpStreamTitle").textContent,"second");
});
test("Add is explicit, session guarded, duplicate submits blocked and errors persist",async()=>{
  const f=fixture(), read=f.controller.refresh();
  f.requests[0].resolve(status);f.requests[1].resolve([]);await read;
  assert.equal(f.get("tcpListenerForm").hidden,true);
  f.get("tcpAddListener").listeners.click();
  assert.equal(f.get("tcpListenerForm").hidden,false);
  assert.equal(f.get("tcpLocalPort").value,"9000");
  f.get("tcpTargetHost").value="127.0.0.1";f.get("tcpTargetPort").value="9100";
  f.get("tcpListenerForm").listeners.submit({preventDefault(){}});
  f.get("tcpListenerForm").listeners.submit({preventDefault(){}});
  assert.equal(f.requests.length,3);
  assert.match(f.requests[2].path,/^\/api\/tcp\/listeners\?session_id=a&expected_active_session_id=a$/);
  assert.equal(f.requests[2].options.method,"POST");
  assert.deepEqual(JSON.parse(f.requests[2].options.body),{enabled:true,settings:{local_port:9000,target_host:"127.0.0.1",target_port:9100}});
  assert.equal(f.get("tcpSaveListener").disabled,true);
  f.requests[2].resolve({},409);await tick();
  f.requests[3].resolve(status);f.requests[4].resolve([]);await tick();
  assert.match(f.get("tcpSettingsError").textContent,/409/);
  assert.equal(f.get("tcpListenerForm").hidden,false,"the form stays open with the error");
  assert.equal(f.get("tcpSaveListener").disabled,false);
});
test("partial history and storage errors remain visible",async()=>{
  const f=fixture(), pending=f.controller.refresh();
  f.requests[0].resolve({...status,persistence_error:true});f.requests[1].resolve([{id:"x",target:"<script>",peer:"127.0.0.1",status:"closed",client_bytes:200,server_bytes:0,capture_truncated:true}]);await pending;
  assert.match(f.get("tcpHistoryStatus").textContent,/storage/);
  const row=f.get("tcpHistoryRows").children[0];
  assert.equal(row.children[2].textContent,"<script>");
  assert.equal(row.children[4].textContent,"Closed · partial · not saved");
});
test("a connection that was open when Sniper was killed says so, not that it closed or is unsaved",async()=>{
  const f=fixture(), pending=f.controller.refresh();
  f.requests[0].resolve(status);f.requests[1].resolve([{id:"x",target:"127.0.0.1",peer:"127.0.0.1",status:"interrupted",client_bytes:200,server_bytes:0,capture_truncated:true,durable:false}]);await pending;
  assert.equal(f.get("tcpHistoryRows").children[0].children[4].textContent,"Interrupted · partial · Sniper ended");
  assert.equal(f.get("tcpHistoryRows").children[0].children[4].title,"Interrupted · partial · Sniper ended", "the column is narrower than this");
});
test("a listener's switch turns it off for this session, and a late answer is ignored",async()=>{
  const f=fixture(), pending=f.controller.refresh();
  f.requests[0].resolve(runningStatus);f.requests[1].resolve([]);await pending;
  const toggle=f.get("tcpListenerRows").children[0].children[0].children[0];
  assert.equal(toggle.dataset.listenerToggle,"l1");
  f.get("tcpListenerRows").listeners.click({target:{closest:selector=>selector==="[data-listener-toggle]"?toggle:null}});
  assert.match(f.requests[2].path,/^\/api\/tcp\/listeners\/l1\?session_id=a&expected_active_session_id=a$/);
  assert.equal(f.requests[2].options.method,"PUT");
  assert.deepEqual(JSON.parse(f.requests[2].options.body),{enabled:false,settings:runningStatus.listeners[0].settings});
  f.session("b");f.controller.reset();
  f.requests[2].resolve(status);await tick();
  assert.equal(f.requests.length,3);
  assert.equal(f.get("tcpListenerStatus").textContent,"Unavailable");
});
test("invalid or excessive captured bytes fail closed",()=>{
  assert.throws(()=>tcp.streamBytes({chunks:[{direction:"client_to_server",offset:0,data_base64:"%%%"}]},"client_to_server"));
  assert.throws(()=>tcp.streamBytes({chunks:[{direction:"client_to_server",offset:0,data_base64:Buffer.alloc(1048577).toString("base64")}]},"client_to_server"),/too large/);
});
test("newer poll detail wins over older selection detail for the same connection",async()=>{
  const f=fixture(), first=f.controller.select("x"), poll=f.controller.refresh();
  f.requests[1].resolve(status);f.requests[2].resolve([{id:"x",target:"127.0.0.1",status:"open"}]);await tick();
  f.requests[3].resolve({id:"x",target:"127.0.0.1",status:"closed",durable:true,capture_truncated:true,chunks:[{direction:"client_to_server",offset:0,data_base64:"TkVX"}]});await poll;
  assert.match(shown(f.get("tcpStreamBytes")),/4e 45 57/);
  f.requests[0].resolve({id:"x",target:"127.0.0.1",status:"open",durable:false,chunks:[{direction:"client_to_server",offset:0,data_base64:"Tw=="}]});await first;
  assert.match(shown(f.get("tcpStreamBytes")),/4e 45 57/);
  assert.match(f.get("tcpStreamMeta").textContent,/Partial/);
});
test("old detail errors are ignored and current detail failure does not erase listener status",async()=>{
  const f=fixture(), old=f.controller.select("x"), poll=f.controller.refresh();
  f.requests[1].resolve(runningStatus);
  f.requests[2].resolve([{id:"x",target:"127.0.0.1",status:"open"}]);await tick();
  f.requests[3].resolve({},404);await poll;
  assert.match(f.get("tcpHistoryError").textContent,/404/);
  assert.equal(f.get("tcpListenerStatus").textContent,"");
  f.requests[0].resolve({},500);await old;
  assert.match(f.get("tcpHistoryError").textContent,/404/);
  assert.doesNotMatch(f.get("tcpHistoryError").textContent,/500/);
});
test("only live stream duration advances; interrupted duration stays unknown", async () => {
  const f = fixture(), originalNow = Date.now;
  let now = Date.parse("2026-01-01T00:00:10Z");
  Date.now = () => now;
  const records = ["interrupted", "closed", "failed", "stopped", "open", "connecting"].map(status => ({
    id: status, target: status, status, started_at: "2026-01-01T00:00:00Z", ended_at: null,
    client_bytes: 0, server_bytes: 0
  }));
  records.push({...records[1], id:"known-end", ended_at:"2026-01-01T00:00:03Z"});
  try {
    for (const liveDuration of ["10.0 s", "70.0 s"]) {
      const pending = f.controller.refresh(), index = f.requests.length - 2;
      f.requests[index].resolve(status); f.requests[index + 1].resolve(records); await pending;
      const durations = f.get("tcpHistoryRows").children.map(row => row.children[7].textContent);
      assert.deepEqual(durations, ["—", "—", "—", "—", liveDuration, liveDuration, "3.0 s"]);
      now += 60000;
    }
  } finally { Date.now = originalNow; }
});

test('connection list marks truncated intercept events partial without losing durability status', async () => {
  const f = fixture(), read = f.controller.refresh();
  const base = {target:'example.com:9000',peer:'127.0.0.1:9001',client_bytes:0,server_bytes:0,capture_truncated:false,intercept_truncated:true};
  f.requests[0].resolve(status);
  f.requests[1].resolve([
    {...base,id:'saved',status:'closed',durable:true},
    {...base,id:'unsaved',status:'closed',durable:false},
    {...base,id:'live',status:'open',durable:false}
  ]);
  await read;
  assert.deepEqual(f.get('tcpHistoryRows').children.map(row=>row.children[4].textContent),
    ['Closed · partial','Closed · partial · not saved','Open · partial']);
});

const runningStatus = {...status, enabled:true, listeners:[listener("l1",9000)]};
async function pollStatus(f, nextStatus, records = []) {
  const poll = f.controller.refresh(), index = f.requests.length - 2;
  f.requests[index].resolve(nextStatus); f.requests[index + 1].resolve(records); await poll;
}
test("full history distinguishes listener on from new accepts and retains pending rows without mutations", async () => {
  const f = fixture();
  await pollStatus(f, {...runningStatus,history_count:256}, [{id:"live",target:"127.0.0.1",status:"open",pending_count:2,pending_directions:["client_to_server"],client_bytes:3,server_bytes:0}]);
  assert.equal(f.get("tcpListenerStatus").textContent,"History full (256/256)");
  assert.match(f.get("tcpHistoryStatus").textContent,/History full/);
  assert.match(f.get("tcpHistoryRows").children[0].children[4].textContent,/2 paused/);
  assert.match(f.get("tcpSettingsError").textContent,/relayed but not recorded/);
  assert.equal(f.requests.length,2);
  assert.ok(f.requests.every(r => !r.options));
});
test("normal listener, stopped full history and storage recovery have truthful status", async () => {
  const f = fixture();
  await pollStatus(f, {...runningStatus,history_count:255});
  assert.equal(f.get("tcpListenerStatus").textContent,"");
  assert.equal(f.get("tcpSettingsError").textContent,"");
  await pollStatus(f, {...status,history_count:256});
  assert.equal(f.get("tcpListenerStatus").textContent,"History full (256/256)");
  await pollStatus(f, {...runningStatus,persistence_error:true});
  assert.equal(f.get("tcpListenerStatus").textContent,"History storage unavailable");
  await pollStatus(f, runningStatus);
  assert.equal(f.get("tcpSettingsError").textContent,"");
  assert.doesNotMatch(f.get("tcpHistoryStatus").textContent,/blocked|storage/);
});
test("newer rows at cap override a pre-cap status snapshot", async () => {
  const f=fixture();
  await pollStatus(f, {...runningStatus,history_count:255}, Array.from({length:256},(_,i)=>({id:String(i),status:"closed"})));
  assert.match(f.get("tcpListenerStatus").textContent,/History full \(256\/256\)/);
});
test("session switch clears cap and pending counts and ignores stale full response", async () => {
  const f=fixture();
  await pollStatus(f, {...runningStatus,history_count:256}, [{id:"old",status:"open",pending_count:1}]);
  const stale=f.controller.refresh(), index=f.requests.length-2;
  f.session("b"); f.controller.reset();
  assert.doesNotMatch(f.get("tcpHistoryStatus").textContent,/blocked|pending|Listener off/);
  await pollStatus(f,status);
  f.requests[index].resolve({...runningStatus,history_count:256}); f.requests[index+1].resolve([{id:"old",pending_count:9}]); await stale;
  assert.equal(f.get("tcpListenerStatus").textContent,"");
  assert.equal(f.get("tcpSettingsError").textContent,"");
  assert.doesNotMatch(f.get("tcpHistoryStatus").textContent,/blocked|pending/);
});
test("empty filtered history does not suggest configuring another listener", async () => {
  const f=fixture();
  await pollStatus(f,{...runningStatus,history_count:256},Array.from({length:256},(_,i)=>({id:String(i),status:"closed"})));
  f.get("tcpLiveOnly").listeners.click();
  assert.equal(f.get("tcpHistoryRows").children[0].children[0].textContent,"No live connections");
  assert.equal(f.get("tcpLiveOnly").hidden,false);
  assert.match(f.get("tcpHistoryStatus").textContent,/History full \(256\/256\)/);
  f.get("tcpLiveOnly").listeners.click();
  await pollStatus(f,status);
  assert.equal(f.get("tcpHistoryRows").children[0].children[0].textContent,"No TCP connections yet");
  assert.equal(f.get("tcpStreamBytes").classList["nothing-listed"],true);
  assert.equal(f.get("tcpLiveOnly").hidden,true);
});
test("history counts above the cap remain blocked rather than appearing recovered", async () => {
  const f=fixture();
  await pollStatus(f,{...runningStatus,history_count:257});
  assert.equal(f.get("tcpListenerStatus").textContent,"History full (257/256)");
});
test("TCP admission warnings wrap instead of hiding behind an ellipsis", () => {
  const css=require("node:fs").readFileSync(require("node:path").join(__dirname,"../web/styles.css"),"utf8");
  assert.match(css,/#tcpHistoryStatus\s*\{[^}]*white-space:\s*normal;[^}]*overflow-wrap:\s*anywhere;/);
});
test("the relay's own fields take the app's control look, not the browser's white default", () => {
  const css=require("node:fs").readFileSync(require("node:path").join(__dirname,"../web/styles.css"),"utf8").replace(/\/\*[\s\S]*?\*\//g,"");
  const rules=[...css.matchAll(/([^{}]+)\{([^}]*)\}/g)].map(([, selector, body]) => ({selectors:selector.split(",").map(part => part.trim()), body}));
  const themed=selector => rules.some(rule => rule.selectors.includes(selector) && /background:\s*var\(--/.test(rule.body));
  for (const selector of ["#tcpSearch","#tcpInterceptMatch","#tcpSplit","#tcpSplitDelimiter","#tcpReplayHost","#tcpReplayPort","#tcpReplayWait",".tcp-replay-message textarea"]) assert.ok(themed(selector), selector);
});
test("listener normalizes IPv6 and rejects host:port and malformed brackets", () => {
  for (const host of ["::1", "[::1]", "[0:0:0:0:0:0:0:1]"]) assert.equal(tcp.validateSettings("9000",host,"9100").target_host,"::1");
  for (const host of ["localhost:1234","127.0.0.1:80","[::1]:80","[localhost]","[::1","::1]","[[::1]]","fe80::1%eth0"]) assert.throws(()=>tcp.validateSettings("9000",host,"9100"));
});
test("configuration errors reveal only recognized actionable messages", async () => {
  const conflict="Local port 9000 is already in use. Choose another Local port or stop the listener using it.";
  assert.equal(await tcp.requestError({status:400,text:async()=>conflict}),conflict);
  for (const body of ["<script>alert(1)</script>","secret upstream traffic",conflict+"\n", "x".repeat(10000)]) assert.match(await tcp.requestError({status:400,text:async()=>body}),/TCP request failed/);
  assert.match(await tcp.requestError({status:400,text:async()=>{throw Error()}}),/400/);
  assert.match(await tcp.requestError({status:409,text:async()=>conflict}),/409/);
  // A listener that starts in a session nothing reaches opens that session's
  // port, so what refuses the port comes back from the listener change.
  for (const refusal of ["16 session ports are open, which is the most; close one first",
    "port 8101, which this session keeps, did not open (Address already in use (os error 48)); free it and try again",
    "the next 64 port numbers are all in use; free one and try again",
    "the session's port closed before its listener started; try again"]) {
    assert.equal(await tcp.requestError({status:409,text:async()=>refusal}),refusal);
    assert.match(await tcp.requestError({status:409,text:async()=>refusal+" "}),/409/);
    assert.match(await tcp.requestError({status:400,text:async()=>refusal}),/400/);
  }
  assert.match(await tcp.requestError({status:409,text:async()=>"port 8101, which this session keeps, did not open (<b>); free it and try again"}),/409/);
});

test("a listener that is on in a session nothing reaches says so, and is not shown as failed", async () => {
  const waiting = {...status, listeners:[listener("l1", 9000, {running:false})]};
  const idle = fixture({receiving: () => false});
  await pollStatus(idle, waiting);
  assert.deepEqual(listenerRows(idle), [["127.0.0.1:9000", "127.0.0.1:9100", "Not receiving"]]);
  assert.notEqual(idle.get("tcpListenerRows").children[0].children[3].className, "tcp-listener-error");
  // The section says the same, not "Off" beside a switch that is on.
  assert.equal(idle.get("tcpListenerStatus").textContent, "Not receiving");
  await pollStatus(idle, {...status, listeners:[listener("l1", 9000, {enabled:false, running:false})]});
  assert.equal(idle.get("tcpListenerStatus").textContent, "");
  await pollStatus(idle, waiting);
  // One that did not start says why, whatever the session receives.
  await pollStatus(idle, twoListeners);
  assert.equal(listenerRows(idle)[1][2], twoListeners.listeners[0].error);
  assert.equal(idle.get("tcpListenerRows").children[1].children[3].className, "tcp-listener-error");
  // In a session that receives, on and not running is a failure.
  const fed = fixture();
  await pollStatus(fed, waiting);
  assert.deepEqual(listenerRows(fed), [["127.0.0.1:9000", "127.0.0.1:9100", "Not running"]]);
  assert.equal(fed.get("tcpListenerRows").children[0].children[3].className, "tcp-listener-error");
});

// The status is read again every second. A listener's row that has not
// changed stays the same element: making a new one each time took the
// keyboard's focus from its switch.
test("a poll that brings nothing new leaves the listener rows as they are", async () => {
  const f = fixture();
  await pollStatus(f, runningStatus);
  const row = f.get("tcpListenerRows").children[0], toggle = row.children[0].children[0];
  await pollStatus(f, {...runningStatus, history_count:1});
  assert.equal(f.get("tcpListenerRows").children[0], row);
  assert.equal(f.get("tcpListenerRows").children[0].children[0].children[0], toggle);
  // What the row shows did change: it is drawn again.
  await pollStatus(f, {...runningStatus, listeners:[listener("l1", 9000, {running:false, error:"Local port 9000 is already in use. Choose another Local port or stop the listener using it."})]});
  assert.notEqual(f.get("tcpListenerRows").children[0], row);
  assert.match(listenerRows(f)[0][2], /already in use/);
  // So is one whose switch must stop taking presses while a change is sent.
  const stable = f.get("tcpListenerRows").children[0];
  f.get("tcpListenerRows").listeners.click({target:{closest:selector=>selector==="[data-listener-toggle]"?stable.children[0].children[0]:null}});
  assert.notEqual(f.get("tcpListenerRows").children[0], stable);
  assert.equal(f.get("tcpListenerRows").children[0].children[0].children[0].disabled, true);
});

test("a listener change that went through tells the app, which reads where each session receives", async () => {
  let told = 0;
  const f = fixture({changed: () => { told++; }}), pending = f.controller.refresh();
  f.requests[0].resolve(runningStatus); f.requests[1].resolve([]); await pending;
  const toggle = f.get("tcpListenerRows").children[0].children[0].children[0];
  const press = () => f.get("tcpListenerRows").listeners.click({target:{closest:selector=>selector==="[data-listener-toggle]"?toggle:null}});
  press();
  f.requests[2].resolve("Local port 9000 is already in use. Choose another Local port or stop the listener using it.", 400); await tick();
  f.requests[3].resolve(runningStatus); f.requests[4].resolve([]); await tick();
  assert.equal(told, 0, "a change that was refused changed nothing");
  press();
  f.requests[5].resolve(runningStatus); await tick();
  assert.equal(told, 1);
});

test("a new listener's bind conflict is shown and nothing is retried",async()=>{
  const f=fixture(), read=f.controller.refresh();
  f.requests[0].resolve(status);f.requests[1].resolve([]);await read;
  f.get("tcpAddListener").listeners.click();
  f.get("tcpLocalPort").value="9000";f.get("tcpTargetHost").value="[::1]";f.get("tcpTargetPort").value="9100";
  f.get("tcpListenerForm").listeners.submit({preventDefault(){}});
  assert.equal(JSON.parse(f.requests[2].options.body).settings.target_host,"::1");
  const error="Local port 9000 is already in use. Choose another Local port or stop the listener using it.";
  f.requests[2].resolve(error,400);await tick();
  f.requests[3].resolve(status);f.requests[4].resolve([]);await tick();
  assert.equal(f.get("tcpSettingsError").textContent,error);
  assert.equal(f.get("tcpSettingsFooter").hidden,false,"its line is on the screen");
  assert.equal(f.requests.filter(r=>r.options?.method==="POST").length,1);
});

test("failure labels are fixed, contextual and unknown-safe", () => {
  for (const [code, label] of [["guarded_target","Target is Sniper itself"],["outside_scope","Target is out of scope"],["tls_failed","TLS handshake failed"],["proxy_failed","Upstream proxy failed"],["resolution_timeout","Name lookup timed out"],["resolution_failed","Name lookup failed"],["connect_timeout","Connection timed out"],["connection_refused","Connection refused"],["connect_failed","Connection failed"],["self_target","Target is this listener"],["relay_failed","Stream interrupted"],["storage_failed","History storage failed"]]) {
    assert.equal(tcp.statusLabel({status:"failed",failure:code}),"Failed · "+label);
    assert.equal(tcp.statusLabel({status:"stopped",failure:code}),"Stopped");
  }
  for(const failure of [undefined,null,"future_code","<img src=x onerror=secret>","__proto__","constructor"]) assert.equal(tcp.statusLabel({status:"failed",failure}),"Failed");
});
test("failure appears in history and detail without exposing unknown strings", async () => {
  const f=fixture(), read=f.controller.refresh();
  f.requests[0].resolve(status); f.requests[1].resolve([{id:"x",target:"loopback",peer:"local",status:"failed",failure:"connection_refused",client_bytes:0,server_bytes:0}]); await read;
  assert.match(f.get("tcpHistoryRows").children[0].children[4].textContent,/Connection refused/);
  const selected=f.controller.select("x");f.requests[2].resolve({id:"x",target:"loopback",status:"failed",failure:"connection_refused",chunks:[]});await selected;
  assert.equal(f.get("tcpStreamTitle").textContent,"loopback");
});

test('active cap shows waiting admission, preserves controls and clears after slot frees', async()=>{
  const f=fixture();
  await pollStatus(f,{...runningStatus,active_count:32,active_limit:32});
  assert.equal(f.get('tcpListenerStatus').textContent,'32 of 32 connections; new ones wait');
  assert.match(f.get('tcpHistoryStatus').textContent,/new ones wait/);
  assert.equal(f.get('tcpSettingsError').textContent,'');
  assert.ok(f.requests.every(r=>!r.options));
  await pollStatus(f,{...runningStatus,active_count:31,active_limit:32});
  assert.equal(f.get('tcpListenerStatus').textContent,"");
  await pollStatus(f,{...runningStatus,active_count:32,active_limit:32,history_count:256});
  assert.match(f.get('tcpListenerStatus').textContent,/History full/);
  assert.doesNotMatch(f.get('tcpListenerStatus').textContent,/new ones wait/);
  await pollStatus(f,{...status,active_count:32,active_limit:32});
  assert.equal(f.get('tcpListenerStatus').textContent,"");
});
test('a UDP listener at its cap makes no client wait', async()=>{
  const f=fixture(), udp={...runningStatus.listeners[0],settings:{...runningStatus.listeners[0].settings,protocol:"udp"}};
  await pollStatus(f,{...runningStatus,listeners:[udp],active_count:32,active_limit:32});
  assert.equal(f.get('tcpListenerStatus').textContent,"");
  await pollStatus(f,{...runningStatus,listeners:[udp,...runningStatus.listeners],active_count:64,active_limit:64});
  assert.equal(f.get('tcpListenerStatus').textContent,'64 of 64 connections; new ones wait');
});
test('session switch clears active cap and rejects late status', async()=>{
  const f=fixture(); await pollStatus(f,{...runningStatus,active_count:32,active_limit:32});
  const poll=f.controller.refresh(),index=f.requests.length-2;
  f.session('b');f.controller.reset();await pollStatus(f,status);
  f.requests[index].resolve({...runningStatus,active_count:32,active_limit:32});f.requests[index+1].resolve([]);await poll;
  assert.equal(f.get('tcpListenerStatus').textContent,"");
  assert.doesNotMatch(f.get('tcpHistoryStatus').textContent,/new ones wait/);
});


test("unsaved records offer Stop and retry saving, which clears once saved", async () => {
  const f = fixture();
  await pollStatus(f, {...status, persistence_error:true, history_count:1}, [{id:"saved-later",status:"stopped",durable:false}]);
  assert.equal(f.get("tcpRetrySaving").hidden,false);
  assert.match(f.get("tcpSettingsError").textContent,/Restore storage, then stop and retry saving/);
  f.get("tcpRetrySaving").listeners.click();
  assert.match(f.requests[2].path,/^\/api\/tcp\/stop\?/);
  assert.equal(f.get("tcpRetrySaving").disabled,true);
  f.requests[2].resolve({...status,persistence_error:false}); await tick();
  f.requests[3].resolve({...status,persistence_error:false}); f.requests[4].resolve([{id:"saved-later",status:"stopped",durable:true}]); await tick();
  assert.equal(f.get("tcpRetrySaving").hidden,true);
  assert.equal(f.get("tcpSettingsFooter").hidden,true);
  assert.equal(f.get("tcpSettingsError").textContent,"");
});
test("safe persistence and shutdown messages survive response filtering", async () => {
  const unsaved="TCP capture stopped, but 2 connection record(s) are not saved. Keep Sniper open, restore storage, then retry saving.";
  const shutdown="TCP capture cannot start while Sniper is shutting down";
  assert.equal(await tcp.requestError({status:500,text:async()=>unsaved}),unsaved);
  assert.equal(await tcp.requestError({status:503,text:async()=>shutdown}),shutdown);
  for (const status of [500,503]) {
    assert.match(await tcp.requestError({status,text:async()=>"private storage path or captured payload"}),/TCP request failed/);
  }
});

test("a retry that failed is cleared once another window saves the records", async () => {
  const f=fixture();
  const failed={...status,persistence_error:true,history_count:1};
  await pollStatus(f,failed);
  f.get("tcpRetrySaving").listeners.click();
  f.requests[2].resolve("TCP capture stopped, but 1 connection record(s) are not saved. Keep Sniper open, restore storage, then retry saving.",500);await tick();
  f.requests[3].resolve(failed);f.requests[4].resolve([{id:"x",status:"stopped",durable:false}]);await tick();
  assert.match(f.get("tcpSettingsError").textContent,/not saved/);
  await pollStatus(f,{...status,persistence_error:false},[{id:"x",status:"stopped",durable:true}]);
  assert.equal(f.get("tcpSettingsError").textContent,"");
});


test("↑/↓ move the selection through the rows as shown, and a poll keeps it", async () => {
  const f = fixture({arrowStep: event => event.step || 0});
  const rows = [{id:"c2", target:"example.com:9001", status:"open", client_bytes:0, server_bytes:0},
    {id:"c1", target:"example.com:9000", status:"closed", client_bytes:0, server_bytes:0}];
  await pollStatus(f, status, rows);
  assert.deepEqual(f.get("tcpHistoryRows").children.map(row => row.children[0].textContent), ["2", "1"]);
  const detail = () => f.requests.at(-1).path;
  f.keydown({step:1}); assert.match(detail(), /connections\/c2\?/);
  f.keydown({step:1}); assert.match(detail(), /connections\/c1\?/);
  const count = f.requests.length;
  f.keydown({step:1}); assert.equal(f.requests.length, count, "no row past the end");
  f.keydown({step:0}); assert.equal(f.requests.length, count, "a key the app keeps does not move");
  const poll = f.controller.refresh(), index = f.requests.length - 2;
  f.requests[index].resolve(status); f.requests[index + 1].resolve(rows); await tick();
  assert.match(detail(), /connections\/c1\?/, "the poll reads the row still selected");
  f.requests.at(-1).resolve({...rows[1], chunks: []}); await poll;
});

// Both directions read as one conversation, in the order Sniper read them, as
// Wireshark's Follow TCP Stream shows a connection.
test("the stream reads as one conversation in the order it was read", async () => {
  const chunk = (sequence, direction, offset, text) => ({sequence, direction, offset, at:"2026-01-01T00:00:00.250Z", data_base64:Buffer.from(text).toString("base64")});
  const record = {id:"x", target:"example.com:9000", status:"closed", durable:true, client_bytes:7, server_bytes:6,
    chunks:[chunk(3,"client_to_server",4,"GET\n"), chunk(1,"client_to_server",0,"HI\n\n"), chunk(2,"server_to_client",0,"HELLO\n")]};
  assert.deepEqual(tcp.conversation(record).map(part => [part.direction, Buffer.from(part.bytes).toString()]),
    [["client_to_server","HI\n\n"],["server_to_client","HELLO\n"],["client_to_server","GET\n"]]);
  assert.deepEqual(tcp.conversation(record, "server_to_client").map(part => Buffer.from(part.bytes).toString()), ["HELLO\n"]);
  const f = fixture(); f.get("tcpDirection").value = "both";
  const selected = f.controller.select("x"); f.requests[0].resolve(record); await selected;
  const blocks = f.get("tcpStreamBytes").children;
  assert.deepEqual(blocks.map(block => block.className), ["tcp-chunk tcp-chunk-out", "tcp-chunk tcp-chunk-in", "tcp-chunk tcp-chunk-out"]);
  assert.match(blocks[0].children[0].textContent, /^→ 4 B · \d\d:\d\d:\d\d\.250$/);
  assert.match(blocks[1].children[0].textContent, /^← 6 B/);
  assert.match(blocks[2].children[1].textContent, /^00000004 /, "offsets continue within a direction");
  assert.equal(f.get("tcpStreamMeta").textContent, "7 B sent · 6 B received");
});

test("a header click sorts the list, and a second click reverses it", async () => {
  const f = fixture();
  const rows = [{id:"a", target:"b.example.com:1", status:"closed", client_bytes:300, server_bytes:0},
    {id:"b", target:"a.example.com:1", status:"closed", client_bytes:20, server_bytes:0},
    {id:"c", target:"c.example.com:1", status:"open", client_bytes:1000, server_bytes:0}];
  await pollStatus(f, status, rows);
  const click = key => f.get("tcpHistoryHead").listeners.click({target:{closest: selector => selector === "[data-sort]" ? {dataset:{sort:key}} : null}});
  const order = () => f.get("tcpHistoryRows").children.map(row => row.children[2].textContent);
  assert.deepEqual(order(), ["b.example.com:1", "a.example.com:1", "c.example.com:1"], "newest first by #");
  click("client_bytes"); assert.deepEqual(order(), ["a.example.com:1", "b.example.com:1", "c.example.com:1"]);
  click("client_bytes"); assert.deepEqual(order(), ["c.example.com:1", "b.example.com:1", "a.example.com:1"]);
  click("target"); assert.deepEqual(order(), ["a.example.com:1", "b.example.com:1", "c.example.com:1"]);
  f.get("tcpLiveOnly").listeners.click(); assert.deepEqual(order(), ["c.example.com:1"]);
});

const twoListeners = {...status, enabled:true, listeners:[
  listener("l2", 9001, {running:false, error:"Local port 9001 is already in use. Choose another Local port or stop the listener using it."}),
  listener("l1", 9000), listener("l3", 9002, {enabled:false, running:false})]};
const listenerRows = f => f.get("tcpListenerRows").children.map(row => row.children.slice(1).map(cell => cell.textContent));
test("listener rows show where they listen, where they go and why one is not running", async () => {
  const f = fixture();
  await pollStatus(f, twoListeners);
  assert.deepEqual(listenerRows(f), [
    ["127.0.0.1:9000", "127.0.0.1:9100", "Listening"],
    ["127.0.0.1:9001", "127.0.0.1:9100", "Local port 9001 is already in use. Choose another Local port or stop the listener using it."],
    ["127.0.0.1:9002", "127.0.0.1:9100", "Off"]]);
  assert.equal(f.get("tcpListenerRows").children[1].children[3].className, "tcp-listener-error");
  assert.equal(f.get("tcpListenerStatus").textContent, "");
  await pollStatus(f, status);
  // Without a listener there is the head and "Add".
  assert.equal(f.get("tcpListenerShell").hidden, true);
});
test("a row click edits a listener; Save keeps it on or off; Remove deletes it", async () => {
  const goesOn = [], f = fixture({ goOnHere: to => goesOn.push(to) });
  await pollStatus(f, twoListeners);
  const click = id => f.get("tcpListenerRows").listeners.click({target:{closest: selector => selector === "tr[data-listener-id]" ? {dataset:{listenerId:id}} : null}});
  click("l3");
  assert.equal(f.get("tcpListenerForm").hidden, false);
  assert.equal(f.get("tcpRemoveListener").hidden, false);
  assert.equal(f.get("tcpLocalPort").value, "9002");
  f.get("tcpTargetPort").value = "9200";
  f.get("tcpListenerForm").listeners.submit({preventDefault(){}});
  assert.match(f.requests[2].path, /^\/api\/tcp\/listeners\/l3\?/);
  assert.equal(f.requests[2].options.method, "PUT");
  assert.deepEqual(JSON.parse(f.requests[2].options.body), {enabled:false, settings:{local_port:9002, target_host:"127.0.0.1", target_port:9200}});
  f.requests[2].resolve(twoListeners); await tick();
  f.requests[3].resolve(twoListeners); f.requests[4].resolve([]); await tick(); await tick();
  assert.equal(f.get("tcpListenerForm").hidden, true, "a saved edit closes the form");
  assert.deepEqual(goesOn, [f.get("tcpListenerShell")], "and its Save with it, so the focus goes to the list");
  click("l1");
  f.get("tcpRemoveListener").listeners.click();
  assert.match(f.requests[5].path, /^\/api\/tcp\/listeners\/l1\?/);
  assert.equal(f.requests[5].options.method, "DELETE");
});
// Its fields came at the end of the page and Save below the window.
test("the form of a listener opens with its Save in view", async () => {
  const f = fixture(), views = [];
  await pollStatus(f, status);
  f.get("tcpSaveListener").scrollIntoView = options => views.push(options.block);
  f.get("tcpAddListener").listeners.click();
  assert.deepEqual(views, ["nearest"]);
});
test("the toolbar names one listener, counts several, or says off", async () => {
  const f = fixture();
  await pollStatus(f, {...status, listeners:[]});
  assert.equal(f.get("tcpOpenSettings").textContent, "Add listener", "there is none that could be off");
  await pollStatus(f, runningStatus);
  assert.equal(f.get("tcpOpenSettings").textContent, "127.0.0.1:9000 → 127.0.0.1:9100");
  await pollStatus(f, {...status, enabled:true, listeners:[listener("l1", 9000), listener("l2", 9001)]});
  assert.equal(f.get("tcpOpenSettings").textContent, "2 listeners");
  await pollStatus(f, {...status, listeners:[listener("l1", 9000, {enabled:false, running:false})]});
  assert.equal(f.get("tcpOpenSettings").textContent, "Listener off");
});
// It led to the list of listeners, where Add had to be pressed once more.
test("Add listener over an empty TCP list opens the form for one", async () => {
  const f = fixture(), press = () => f.get("tcpOpenSettings").listeners.click();
  press();
  assert.equal(f.focusCalls.length, 0, "nothing is known of the listeners yet");
  await pollStatus(f, status);
  press();
  assert.equal(f.get("tcpListenerForm").hidden, false);
  assert.equal(f.document.activeElement, f.get("tcpTargetHost"));
  f.get("tcpTargetHost").value = "example.com";
  press();
  assert.equal(f.get("tcpTargetHost").value, "example.com", "what is typed stays");
  const other = fixture();
  await pollStatus(other, {...status, listeners:[listener("l1", 9000, {enabled:false, running:false})]});
  other.get("tcpOpenSettings").listeners.click();
  assert.equal(other.get("tcpListenerForm").hidden, true, "one that is off is what it is about");
});
test("history names each connection's listener port", async () => {
  const f = fixture();
  await pollStatus(f, status, [{id:"new", local_port:9001, target:"example.com:1", status:"closed"}, {id:"old", target:"example.com:1", status:"closed"}]);
  assert.deepEqual(f.get("tcpHistoryRows").children.map(row => row.children[1].textContent), ["9001", "—"]);
});
test("↑/↓ move through listeners while their list has focus, and a header click sorts them", async () => {
  const f = fixture({arrowStep: event => event.step || 0});
  await pollStatus(f, twoListeners);
  const key = step => f.get("tcpListenerShell").listeners.keydown({step, preventDefault(){}});
  key(1); assert.equal(f.get("tcpLocalPort").value, "9000");
  key(1); assert.equal(f.get("tcpLocalPort").value, "9001");
  key(-1); assert.equal(f.get("tcpLocalPort").value, "9000");
  const sort = key => f.get("tcpListenerHead").listeners.click({target:{closest: selector => selector === "[data-sort]" ? {dataset:{sort:key}} : null}});
  sort("local_port");
  assert.deepEqual(listenerRows(f).map(row => row[0]), ["127.0.0.1:9002", "127.0.0.1:9001", "127.0.0.1:9000"]);
  sort("status");
  assert.deepEqual(listenerRows(f).map(row => row[2]).slice(0, 2), ["Listening", "Local port 9001 is already in use. Choose another Local port or stop the listener using it."]);
});
test("Clear asks first, then removes ended connections; unrecorded ones are counted", async () => {
  const asked = [];
  const f = fixture({confirm: (message, run, options) => asked.push({message, run, options})});
  await pollStatus(f, {...runningStatus, history_count:256, unrecorded_count:3}, [{id:"a", status:"closed"}, {id:"b", status:"open"}]);
  assert.match(f.get("tcpHistoryStatus").textContent, /3 not recorded/);
  assert.equal(f.get("tcpClearHistory").disabled, false);
  f.get("tcpClearHistory").listeners.click();
  assert.equal(f.requests.length, 2, "nothing is removed before the answer");
  assert.equal(asked[0].options.title, "Clear TCP history");
  asked[0].run();
  assert.match(f.requests[2].path, /^\/api\/tcp\/connections\?session_id=a&expected_active_session_id=a$/);
  assert.equal(f.requests[2].options.method, "DELETE");
});
test("Clear is off while every connection is live, and on when none is listed", async () => {
  const f = fixture();
  await pollStatus(f, runningStatus, [{id:"b", status:"open"}]);
  assert.equal(f.get("tcpClearHistory").disabled, true, "live connections are not cleared");
  // A record that could not be read is not listed, and a clear removes it.
  await pollStatus(f, runningStatus, []);
  assert.equal(f.get("tcpClearHistory").disabled, false, "a record that was set aside can be cleared");
});
test("detail says when a connection went through the proxy, and what a self-target means", async () => {
  const f = fixture(); f.get("tcpDirection").value = "both";
  let selected = f.controller.select("p");
  f.requests[0].resolve({id:"p", target:"db.example.com:5432", status:"closed", durable:true, via_proxy:true, client_bytes:0, server_bytes:0, chunks:[]}); await selected;
  assert.match(f.get("tcpStreamMeta").textContent, /Through the upstream proxy/);
  selected = f.controller.select("s");
  f.requests[1].resolve({id:"s", target:"db.example.com:5432", status:"failed", failure:"self_target", durable:true, client_bytes:0, server_bytes:0, chunks:[]}); await selected;
  assert.match(f.get("tcpStreamMeta").textContent, /hosts entry/);
});
test("a listener can decrypt TLS: the editor sends it, the list and the detail show it", async () => {
  const f = fixture();
  await pollStatus(f, status);
  f.get("tcpAddListener").listeners.click();
  assert.equal(f.get("tcpListenerTls").value, "off");
  f.get("tcpTargetHost").value = "db.example.com"; f.get("tcpTargetPort").value = "5432"; f.get("tcpListenerTls").value = "decrypt";
  f.get("tcpListenerForm").listeners.submit({preventDefault(){}});
  assert.equal(JSON.parse(f.requests[2].options.body).settings.tls, "decrypt");
  const tlsListener = listener("t1", 9000, {settings:{local_port:9000, target_host:"db.example.com", target_port:5432, tls:"decrypt"}});
  f.requests[2].resolve({...status, enabled:true, listeners:[tlsListener]}); await tick();
  f.requests[3].resolve({...status, enabled:true, listeners:[tlsListener]}); f.requests[4].resolve([]); await tick(); await tick();
  assert.equal(listenerRows(f)[0][1], "db.example.com:5432 · decrypt TLS");
  f.get("tcpListenerRows").listeners.click({target:{closest: selector => selector === "tr[data-listener-id]" ? {dataset:{listenerId:"t1"}} : null}});
  assert.equal(f.get("tcpListenerTls").value, "decrypt");
  const selected = f.controller.select("x");
  f.requests.at(-1).resolve({id:"x", target:"db.example.com:5432", status:"closed", durable:true, client_tls:true, server_tls:true, client_bytes:0, server_bytes:0, chunks:[]}); await selected;
  assert.match(f.get("tcpStreamMeta").textContent, /TLS decrypted/);
});
test("search asks the server, lists only matching connections, and says when it stopped early", async () => {
  const f = fixture();
  await pollStatus(f, status, [{id:"a", target:"example.com:1", status:"closed"}, {id:"b", target:"example.com:2", status:"closed"}]);
  f.get("tcpSearch").value = "PI NG"; f.get("tcpSearchKind").value = "text";
  f.get("tcpSearch").listeners.change();
  const asked = f.requests.at(-1);
  assert.equal(asked.path, "/api/tcp/search?session_id=a&contains=PI%20NG&kind=text");
  asked.resolve({ids:["b"], truncated:false}); await tick(); await tick();
  assert.deepEqual(f.get("tcpHistoryRows").children.map(row => row.children[2].textContent), ["example.com:2"]);
  assert.match(f.get("tcpHistoryStatus").textContent, /1 match/);
  f.get("tcpSearch").value = "zz"; f.get("tcpSearch").listeners.change();
  f.requests.at(-1).resolve({ids:[], truncated:true}); await tick(); await tick();
  assert.match(f.get("tcpHistoryStatus").textContent, /search stopped early/);
  const count = f.requests.length;
  f.get("tcpSearch").value = ""; f.get("tcpSearch").listeners.change();
  assert.equal(f.requests.length, count, "clearing the search asks nothing");
  assert.equal(f.get("tcpHistoryRows").children.length, 2);
});
// Enter fires both "change" and "search". The same term must be asked again,
// because traffic has arrived since, or the first try failed. A new term must
// be asked once and not twice.
test("Enter on the same search term asks again, and a new term is asked once", async () => {
  const f = fixture();
  await pollStatus(f, status, [{id:"a", target:"example.com:1", status:"closed"}, {id:"b", target:"example.com:2", status:"closed"}]);
  const enter = () => { f.get("tcpSearch").listeners.change(); f.get("tcpSearch").listeners.search(); };
  const searches = () => f.requests.filter(request => request.path.startsWith("/api/tcp/search")).length;
  f.get("tcpSearch").value = "PING"; f.get("tcpSearchKind").value = "text";
  enter();
  assert.equal(searches(), 1, "one request for a new term");
  f.requests.at(-1).resolve({ids:["b"], truncated:false}); await tick(); await tick();
  assert.match(f.get("tcpHistoryStatus").textContent, /1 match/);
  enter();
  assert.equal(searches(), 2, "the same term is searched again");
  f.requests.at(-1).resolve({ids:["a", "b"], truncated:false}); await tick(); await tick();
  assert.match(f.get("tcpHistoryStatus").textContent, /2 matches/);
  // A search that failed can be tried again without editing the text.
  enter();
  f.requests.at(-1).resolve("nope", 500); await tick(); await tick();
  enter();
  assert.equal(searches(), 4);
  // Leaving the field with the same text is not a new search.
  f.requests.at(-1).resolve({ids:["a"], truncated:false}); await tick(); await tick();
  f.get("tcpSearch").listeners.change();
  assert.equal(searches(), 4);
});

test("the stream's ⋯ menu saves one direction's bytes and copies the stream as hex", async () => {
  const saved = [], copied = [];
  const f = fixture({download: url => saved.push(url), copy: text => copied.push(text)});
  f.get("tcpDirection").value = "both";
  const selected = f.controller.select("x");
  f.requests[0].resolve({id:"x", target:"example.com:1", status:"closed", durable:true, client_bytes:2, server_bytes:1,
    chunks:[{sequence:0, direction:"client_to_server", offset:0, data_base64:"AP8="}, {sequence:1, direction:"server_to_client", offset:0, data_base64:"QQ=="}]});
  await selected;
  f.get("tcpSaveClient").listeners.click();
  f.get("tcpSaveServer").listeners.click();
  assert.deepEqual(saved, ["/api/tcp/connections/x/raw?session_id=a&direction=client_to_server", "/api/tcp/connections/x/raw?session_id=a&direction=server_to_client"]);
  f.get("tcpCopyHex").listeners.click();
  assert.match(copied[0], /^→ 00000000  00 ff/m);
  assert.match(copied[0], /^← 00000000  41/m);
});


test("a listener for other devices: the editor sends its list, the row shows every interface and refusals", async () => {
  const f = fixture();
  await pollStatus(f, status);
  f.get("tcpAddListener").listeners.click();
  assert.equal(f.get("tcpListenerAllowedField").hidden, true);
  f.get("tcpListenerRemote").checked = true; f.get("tcpListenerRemote").listeners.change();
  assert.equal(f.get("tcpListenerAllowedField").hidden, false);
  assert.equal(f.get("tcpListenAddress").textContent, "Listen on every interface");
  f.get("tcpListenerAllowed").value = "192.0.2.0/24\n 2001:db8::1 ";
  f.get("tcpTargetHost").value = "127.0.0.1"; f.get("tcpTargetPort").value = "5432";
  f.get("tcpListenerForm").listeners.submit({preventDefault(){}});
  const settings = JSON.parse(f.requests[2].options.body).settings;
  assert.equal(settings.remote, true);
  assert.deepEqual(settings.allowed_clients, ["192.0.2.0/24", "2001:db8::1"]);
  const open = listener("d1", 9000, {refused: 2, settings: {local_port: 9000, target_host: "127.0.0.1", target_port: 5432, remote: true, allowed_clients: ["192.0.2.0/24"]}});
  f.requests[2].resolve({...status, enabled: true, listeners: [open]}); await tick();
  f.requests[3].resolve({...status, enabled: true, listeners: [open]}); f.requests[4].resolve([]); await tick(); await tick();
  assert.deepEqual(listenerRows(f)[0], ["*:9000", "127.0.0.1:5432", "Listening · 2 refused"]);
});
const piece = (sequence, direction, offset, bytes) => ({sequence, direction, offset, at:"2026-01-01T00:00:00.000Z", data_base64:Buffer.from(bytes).toString("base64")});
const texts = parts => parts.map(part => [part.direction === "client_to_server" ? ">" : "<", Buffer.from(part.bytes).toString("latin1"), Boolean(part.partial)]);
test("a stream splits into messages at a delimiter, across reads and in the order they completed", () => {
  const record = {chunks:[piece(0,"client_to_server",0,"PI"), piece(1,"client_to_server",2,"NG\nPO"), piece(2,"server_to_client",0,"OK\n"), piece(3,"client_to_server",7,"NG\nPA")]};
  assert.deepEqual(texts(tcp.splitMessages(record, "both", {kind:"delimiter", delimiter:[0x0a]})),
    [[">","PING\n",false], ["<","OK\n",false], [">","PONG\n",false], [">","PA",true]]);
  assert.deepEqual(texts(tcp.splitMessages(record, "server_to_client", {kind:"delimiter", delimiter:[0x0a]})), [["<","OK\n",false]]);
  const crlf = {chunks:[piece(0,"client_to_server",0,"A\r"), piece(1,"client_to_server",2,"\nB\r\n")]};
  assert.deepEqual(texts(tcp.splitMessages(crlf, "both", {kind:"delimiter", delimiter:[0x0d, 0x0a]})), [[">","A\r\n",false], [">","B\r\n",false]]);
});
test("a stream splits into length-prefixed messages, big or little endian, with a partial tail", () => {
  const bytes = [0,3,0x61,0x62,0x63, 0,2,0x64];
  const record = {chunks:[piece(0,"client_to_server",0,bytes.slice(0,4)), piece(1,"client_to_server",4,bytes.slice(4))]};
  const split = tcp.splitMessages(record, "both", {kind:"length", size:2, littleEndian:false});
  assert.deepEqual(split.map(part => [...part.bytes]), [[0,3,0x61,0x62,0x63], [0,2,0x64]]);
  assert.deepEqual(split.map(part => Boolean(part.partial)), [false, true]);
  assert.deepEqual(split.map(part => part.offset), [0, 5]);
  const little = {chunks:[piece(0,"server_to_client",0,[2,0,0x41,0x42, 1])]};
  assert.deepEqual(tcp.splitMessages(little, "both", {kind:"length", size:2, littleEndian:true}).map(part => [...part.bytes]), [[2,0,0x41,0x42], [1]]);
  const wide = {chunks:[piece(0,"client_to_server",0,[0,0,0,1,0x7a])]};
  assert.deepEqual(tcp.splitMessages(wide, "both", {kind:"length", size:4, littleEndian:false}).map(part => [...part.bytes]), [[0,0,0,1,0x7a]]);
});
// More messages than are drawn: a live connection keeps its newest, which is
// what is being watched, and one that has ended is read from its start.
test("a stream with more messages than are drawn keeps the newest while it is live", async () => {
  const lines = Array.from({length: 2005}, (_, index) => "m" + index + "\n").join("");
  const draw = async recordStatus => {
    const f = fixture(); f.get("tcpDirection").value = "both"; f.get("tcpSplit").value = "lines";
    const selected = f.controller.select("x");
    f.requests[0].resolve({id:"x", target:"example.com:1", status:recordStatus, durable:recordStatus === "closed",
      client_bytes:lines.length, server_bytes:0, chunks:[piece(0,"client_to_server",0,lines)]});
    await selected;
    const blocks = f.get("tcpStreamBytes").children;
    return {count: blocks.length, first: blocks[0].children[1].textContent, meta: f.get("tcpStreamMeta").textContent};
  };
  const live = await draw("open");
  assert.equal(live.count, 2000);
  // Five messages of three bytes each are left out at the start.
  assert.match(live.first, /^0000000f /);
  assert.match(live.meta, /Showing last 2000 of 2005 messages/);
  const ended = await draw("closed");
  assert.equal(ended.count, 2000);
  assert.match(ended.first, /^00000000 /);
  assert.match(ended.meta, /Showing first 2000 of 2005 messages/);
});

test("Split by in the detail view redraws the stream as messages", async () => {
  const f = fixture(); f.get("tcpDirection").value = "both";
  const selected = f.controller.select("x");
  f.requests[0].resolve({id:"x", target:"example.com:1", status:"closed", durable:true, client_bytes:10, server_bytes:0,
    chunks:[piece(0,"client_to_server",0,"PI"), piece(1,"client_to_server",2,"NG\nPONG\n")]});
  await selected;
  assert.equal(f.get("tcpStreamBytes").children.length, 2, "two reads");
  f.get("tcpSplit").value = "lines"; f.get("tcpSplit").listeners.change();
  assert.equal(f.get("tcpStreamBytes").children.length, 2, "two lines");
  assert.match(f.get("tcpStreamBytes").children[0].children[0].textContent, /^→ 5 B/);
  f.get("tcpSplit").value = "u16be"; f.get("tcpSplit").listeners.change();
  assert.match(shown(f.get("tcpStreamBytes")), /partial/);
});
test("a UDP listener: the editor sends it without TLS, the list and the detail say UDP", async () => {
  const f = fixture();
  await pollStatus(f, status);
  f.get("tcpAddListener").listeners.click();
  f.get("tcpListenerProtocol").value = "udp"; f.get("tcpListenerProtocol").listeners.change();
  assert.equal(f.get("tcpListenerTls").disabled, true);
  assert.equal(f.get("tcpListenerTls").value, "off");
  f.get("tcpTargetHost").value = "127.0.0.1"; f.get("tcpTargetPort").value = "53";
  f.get("tcpListenerForm").listeners.submit({preventDefault(){}});
  const settings = JSON.parse(f.requests[2].options.body).settings;
  assert.equal(settings.protocol, "udp");
  assert.equal(settings.tls, undefined);
  const udp = listener("u1", 9053, {settings: {local_port: 9053, target_host: "127.0.0.1", target_port: 53, protocol: "udp"}});
  f.requests[2].resolve({...status, enabled: true, listeners: [udp]}); await tick();
  f.requests[3].resolve({...status, enabled: true, listeners: [udp]}); f.requests[4].resolve([]); await tick(); await tick();
  assert.equal(listenerRows(f)[0][1], "127.0.0.1:53 · UDP");
  const selected = f.controller.select("x");
  f.requests.at(-1).resolve({id:"x", target:"127.0.0.1:53", status:"closed", durable:true, protocol:"udp", client_bytes:0, server_bytes:0, chunks:[]}); await selected;
  assert.match(f.get("tcpStreamMeta").textContent, /UDP/);
});
test("history and detail say a connection came through the HTTP proxy, a passthrough host or Replay", async () => {
  const f = fixture();
  await pollStatus(f, status, [{id:"c", source:"connect", target:"db.example.com:5432", status:"closed"},
    {id:"p", source:"passthrough", target:"pinned.example.com:443", status:"closed"},
    {id:"r", source:"replay", target:"example.com:1", status:"closed"}]);
  assert.deepEqual(f.get("tcpHistoryRows").children.map(row => row.children[1].textContent), ["Proxy", "Passthrough", "Replay"]);
  let selected = f.controller.select("p");
  f.requests.at(-1).resolve({id:"p", source:"passthrough", target:"pinned.example.com:443", status:"closed", durable:true, client_bytes:0, server_bytes:0, chunks:[]}); await selected;
  assert.match(f.get("tcpStreamMeta").textContent, /Passthrough host, not decrypted/);
  selected = f.controller.select("c");
  f.requests.at(-1).resolve({id:"c", source:"connect", target:"db.example.com:5432", status:"closed", durable:true, client_bytes:0, server_bytes:0, chunks:[]}); await selected;
  assert.match(f.get("tcpStreamMeta").textContent, /CONNECT tunnel from the HTTP proxy/);
});


// WebKit drops the focus of what is turned off or hidden, and the pane is hidden
// for a moment while the new connection is read.
for (const at of ["at once", "with the next frame"]) test(`Send of a TCP Replay leads by keys to the stream it made, or stays where it was: dropped ${at}`, async () => {
  const f = fixture({ intercept: true }), { document } = f, send = f.get("tcpReplaySend"), body = {};
  const list = f.get("tcpReplayMessages"), editor = () => list.children[0]?.children[0];
  list.replaceChildren = (...rows) => { list.children = rows; };
  const drops = (node, name, held) => {
    let value = false;
    Object.defineProperty(node, name, { get: () => value, set(next) { value = next; if (value && held().includes(document.activeElement)) document.activeElement = body; } });
  };
  document.body = body;
  drops(send, "disabled", () => [send]);
  f.get("tcpReplaySurface").contains = (node) => [send, editor()].includes(node);
  if (at === "at once") drops(f.get("tcpReplaySurface"), "hidden", () => [send, editor()]);
  const answer = async (path, data, ok) => { f.requests.filter(({ path: asked }) => asked.startsWith(path)).at(-1).resolve(data, ok); await tick(); };
  const record = (id) => ({ id, target: "127.0.0.1:9000", status: "closed", durable: true, chunks: [{ sequence: 0, direction: "client_to_server", offset: 0, data_base64: "aGk=" }] });
  let shown = 0;
  const made = async (id, before) => {
    await answer("/api/tcp/replay", record(id));
    await answer("/api/tcp/status", status); await answer("/api/tcp/connections?", [record(id), record(before)]); await answer("/api/tcp/connections/" + before, record(before));
    for (const row of f.get("tcpHistoryRows").children) row.scrollIntoView = () => { shown += row.dataset.tcpId === id; };
    await answer("/api/tcp/connections/" + id, record(id));
  };
  f.controller.select("c1"); await answer("/api/tcp/connections/c1", record("c1"));
  f.get("tcpReplayTab").listeners.click();

  send.focus(); send.listeners.click();
  await answer("/api/tcp/replay", "no", 502);
  assert.equal(document.activeElement, send, "a send that failed can be sent again");

  send.listeners.click(); await made("r1", "c1");
  assert.equal(document.activeElement, f.get("tcpStreamTab"));
  assert.equal(shown, 1, "the new connection's row is in view");

  f.get("tcpReplayTab").listeners.click();
  send.focus(); send.listeners.click();
  const typed = editor(); typed.focus(); typed.value = "68 6f"; typed.listeners.input();
  await made("r2", "r1");
  assert.equal(document.activeElement, typed, "who types on is not interrupted");
});

test("after the last held bytes of a connection the next that holds some is on screen, and only after a decision", async () => {
  const held = { c1: 1, c2: 1, c3: 0, c4: 1 };
  const record = (id) => ({ id, index: Number(id.slice(1)), target: `127.0.0.1:900${id.slice(1)}`, status: id === "c4" ? "closed" : "open", durable: true, chunks: [], intercept_events: [], pending_count: held[id] });
  const f = fixture({ intercept: true, request: async (path, options) => {
    const [, id, rest] = /connections\/(c\d)(.*?)\?/.exec(path) || [];
    if (rest?.endsWith("/decision")) held[id] -= 1;
    const answer = path.startsWith("/api/tcp/status") ? status
      : path.startsWith("/api/tcp/intercept") ? { enabled: true, direction: "both", revision: 1, pending_count: 1, paused_count: 1, forwarding_count: 0 }
        : rest === "/pending" ? { items: Array.from({ length: held[id] }, () => ({ pending_id: `${id}-1`, revision: 0, sequence: 1, direction: "client_to_server", original_base64: "aGk=", original_length: 2, state: "pending" })) }
          : id ? record(id) : Object.keys(held).map(record);
    return { ok: true, status: 200, json: async () => answer };
  } });
  const settle = async () => { for (let turn = 0; turn < 12; turn += 1) await tick(); };
  const poll = async () => { await f.controller.refresh(); await settle(); };
  const chosen = () => f.get("tcpPendingPicker").value;
  await poll();
  await f.controller.select("c3");
  f.get("tcpPendingTab").listeners.click();
  await poll();
  assert.equal(chosen(), "", "a connection that the person chose stays, whatever another holds");
  await f.controller.select("c2");
  await settle();
  assert.equal(chosen(), "c2-1");
  f.get("tcpForward").listeners.click();
  await settle();
  assert.equal(chosen(), "c1-1", "the pane stayed empty");
  assert.equal(f.get("tcpForward").disabled, false);
  f.get("tcpDrop").listeners.click();
  await settle();
  assert.equal(chosen(), "", "nothing is held but in one that has ended");
  // As in HTTP, what is held after that is chosen too.
  held.c3 = 1;
  await poll();
  assert.equal(chosen(), "c3-1");
  // Another window lets this one go: that was no decision here.
  held.c3 = 0; held.c2 = 1;
  await poll(); await poll();
  assert.equal(chosen(), "");
  // Nor does it leave what is read in Stream.
  held.c3 = 1;
  await poll();
  f.get("tcpForward").listeners.click();
  f.get("tcpStreamTab").listeners.click();
  await settle();
  assert.equal(f.get("tcpStreamTitle").textContent, "127.0.0.1:9003");
});
