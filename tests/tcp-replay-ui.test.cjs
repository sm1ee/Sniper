const test = require("node:test");
const assert = require("node:assert/strict");
const tcp = require("../web/tcp-capture.js");
const tick = () => new Promise(resolve => setImmediate(resolve));

function fixture() {
  const nodes = new Map(), requests = [], sent = [], typed = [];
  function node() {
    return { value: "", checked: false, children: [], dataset: {}, listeners: {}, textContent: "", disabled: false, hidden: false, attributes: {},
      classList: { toggle() {} }, setAttribute(k, v) { this.attributes[k] = v; }, addEventListener(e, f) { this.listeners[e] = f; },
      append(...n) { this.children.push(...n); }, replaceChildren(...n) { this.children = [...n]; } };
  }
  const document = { getElementById(id) { if (!nodes.has(id)) nodes.set(id, node()); return nodes.get(id); }, createElement: node };
  const controller = tcp.createReplayController({
    document, sessionId: () => "a", writePath: (p, s) => p + "?session_id=" + s + "&expected_active_session_id=" + s,
    request(path, options) {
      let resolve; const promise = new Promise(r => resolve = r);
      requests.push({ path, options, resolve(data, status = 200) { resolve({ ok: status === 200, status, json: async () => data, text: async () => typeof data === "string" ? data : JSON.stringify(data) }); } });
      return promise;
    },
    onSent: (record, typing) => { sent.push(record); typed.push(typing); }
  });
  const get = id => document.getElementById(id);
  const editors = () => get("tcpReplayMessages").children.map(block => block.children[0]);
  return { controller, requests, sent, typed, get, editors, document };
}
const chunk = (sequence, direction, offset, text) => ({ sequence, direction, offset, data_base64: Buffer.from(text).toString("base64") });
const record = { id: "c1", target: "db.example.com:5432", status: "closed", server_tls: true,
  chunks: [chunk(0, "client_to_server", 0, "one"), chunk(1, "server_to_client", 0, "ack"), chunk(2, "client_to_server", 3, "two")] };

test("Replay starts from the connection: its target, its TLS, and each client read as a message", () => {
  const f = fixture();
  f.controller.load(record);
  assert.equal(f.get("tcpReplayHost").value, "db.example.com");
  assert.equal(f.get("tcpReplayPort").value, "5432");
  assert.equal(f.get("tcpReplayTls").checked, true);
  assert.deepEqual(f.editors().map(editor => editor.value), ["6f 6e 65", "74 77 6f"]);
  f.get("tcpReplayTextMode").listeners.click();
  assert.deepEqual(f.editors().map(editor => editor.value), ["one", "two"]);
  f.controller.load({ ...record, target: "[::1]:9000", server_tls: false });
  assert.equal(f.get("tcpReplayHost").value, "::1");
  assert.equal(f.get("tcpReplayTls").checked, false);
});

test("Send posts the edited messages to the target and hands back the new connection", async () => {
  const f = fixture();
  f.controller.load(record);
  f.get("tcpReplayTextMode").listeners.click();
  f.editors()[1].value = "TWO\\r\n"; f.editors()[1].listeners.input();
  f.get("tcpReplayWait").value = "300";
  f.get("tcpReplaySend").listeners.click();
  f.get("tcpReplaySend").listeners.click();
  assert.equal(f.requests.length, 1, "one send at a time");
  assert.match(f.requests[0].path, /^\/api\/tcp\/replay\?session_id=a&expected_active_session_id=a$/);
  assert.deepEqual(JSON.parse(f.requests[0].options.body), {
    target_host: "db.example.com", target_port: 5432, tls: true, wait_ms: 300, from: "c1",
    messages: [Buffer.from("one").toString("base64"), Buffer.from("TWO\r\n").toString("base64")]
  });
  f.requests[0].resolve({ id: "r1", source: "replay" }); await tick();
  assert.deepEqual(f.sent, [{ id: "r1", source: "replay" }]);
  assert.equal(f.get("tcpReplaySend").disabled, false);
});

test("messages can be added and removed, and one that does not parse stops the send", async () => {
  const f = fixture();
  f.controller.load(record);
  f.get("tcpReplayAdd").listeners.click();
  assert.equal(f.editors().length, 3);
  f.get("tcpReplayMessages").listeners.click({ target: { closest: selector => selector === "[data-replay-remove]" ? { dataset: { replayRemove: "0" } } : null } });
  assert.deepEqual(f.editors().map(editor => editor.value), ["74 77 6f", ""]);
  f.get("tcpReplaySend").listeners.click();
  assert.equal(f.requests.length, 0);
  assert.match(f.get("tcpReplayError").textContent, /Message 2/);
  f.editors()[1].value = "zz"; f.editors()[1].listeners.input();
  f.get("tcpReplaySend").listeners.click();
  assert.equal(f.requests.length, 0);
  f.editors()[1].value = "41"; f.editors()[1].listeners.input();
  f.get("tcpReplaySend").listeners.click();
  assert.equal(f.requests.length, 1);
  f.requests[0].resolve("TCP history is full. Clear it to replay.", 409); await tick();
  assert.equal(f.get("tcpReplayError").textContent, "TCP history is full. Clear it to replay.");
});

test("Replay supports messages larger than 16 KiB and ignores responses after reset", async () => {
  const f = fixture();
  const large = Buffer.alloc(20 * 1024, 0x41);
  f.controller.load({ ...record, chunks: [{ sequence: 0, direction: "client_to_server", offset: 0, data_base64: large.toString("base64") }] });
  f.get("tcpReplayTextMode").listeners.click();
  assert.equal(f.editors()[0].value.length, 20 * 1024);
  f.get("tcpReplaySend").listeners.click();
  assert.equal(f.requests.length, 1);
  assert.equal(JSON.parse(f.requests[0].options.body).messages[0], large.toString("base64"));
  f.controller.reset();
  assert.equal(f.get("tcpReplaySend").disabled, false);
  f.requests[0].resolve({ id: "stale", source: "replay" }); await tick();
  assert.deepEqual(f.sent, [], "stale replay completion after session reset must be ignored");
});

test("requestError maps 404 unknown TCP listener to the removed-listener message", async () => {
  const message = await tcp.requestError({ status: 404, text: async () => "unknown TCP listener" });
  assert.equal(message, "This listener was removed. Refresh and try again.");
});

test("Replay preserves unsent edits when reloading the same connection, and reloads on another", () => {
  const f = fixture();
  f.controller.load(record);
  f.get("tcpReplayTextMode").listeners.click();
  f.editors()[0].value = "edited"; f.editors()[0].listeners.input();
  f.controller.load(record);
  assert.deepEqual(f.editors().map(editor => editor.value), ["edited", "two"]);
  f.controller.load({ ...record, id: "c2" });
  assert.deepEqual(f.editors().map(editor => editor.value), ["one", "two"]);
});

// Nothing reached the target, so the new connection holds no bytes to fill the
// form from: it came up empty, with the message gone.
test("a refused send keeps the messages for another try", async () => {
  const f = fixture();
  f.controller.load(record);
  f.get("tcpReplayTextMode").listeners.click();
  f.editors()[0].value = "typed"; f.editors()[0].listeners.input();
  f.get("tcpReplayPort").value = "19498";
  const answer = async (status, chunks) => {
    const failed = { id: `r-${status}`, source: "replay", status, target: "db.example.com:19498", chunks };
    f.get("tcpReplaySend").listeners.click(); f.requests.at(-1).resolve(failed); await tick();
    // The screen selects the connection that the send made.
    f.controller.load(f.sent.at(-1));
    return f.editors().map(editor => editor.value);
  };
  assert.deepEqual(await answer("failed", []), ["typed", "two"]);
  assert.equal(f.get("tcpReplayTls").checked, true);
  assert.deepEqual(await answer("closed", [chunk(0, "client_to_server", 0, "typed")]), ["typed"]);
  f.controller.load(record);
  assert.deepEqual(f.editors().map(editor => editor.value), ["one", "two"], "another connection fills the form");
});

// The new connection is selected when its answer comes, and it filled the form
// with what had been sent.
test("what is typed while a replay is on its way stays, in the field where it is typed", async () => {
  const f = fixture();
  f.controller.load(record);
  f.get("tcpReplayTextMode").listeners.click();
  const editor = f.editors()[0];
  const type = text => { editor.value = text; editor.listeners.input(); };
  const answer = async id => {
    const made = { ...record, id, source: "replay", chunks: [chunk(0, "client_to_server", 0, "first")] };
    f.requests.at(-1).resolve(made); await tick(); f.controller.load(made);
  };
  type("first"); f.get("tcpReplaySend").listeners.click();
  type("next"); await answer("r1");
  assert.equal(f.editors()[0], editor);
  assert.deepEqual(f.editors().map(node => node.value), ["next", "two"]);
  assert.equal(f.typed.at(-1), true);
  // Left alone, the form is that of the new connection, as before.
  f.get("tcpReplaySend").listeners.click(); await answer("r2");
  assert.equal(JSON.parse(f.requests.at(-1).options.body).from, "r1");
  assert.deepEqual(f.editors().map(node => node.value), ["first"]);
  assert.equal(f.typed.at(-1), false);
});

test("a CR that is pasted is written out, since the field would drop it", async () => {
  const f = fixture(), typed = [];
  f.document.execCommand = (command, _, text) => { typed.push([command, text]); return true; };
  f.controller.load(record);
  const paste = (text) => {
    const event = { clipboardData: { getData: () => text }, prevented: false, preventDefault() { this.prevented = true; } };
    f.editors()[0].listeners.paste(event);
    return event.prevented;
  };
  assert.equal(paste("48 0d\r\n0a"), false, "hex has no line endings of its own");
  f.get("tcpReplayTextMode").listeners.click();
  assert.equal(paste("no\nCR"), false);
  assert.equal(paste("GET / HTTP/1.1\r\n\r\n"), true);
  assert.deepEqual(typed, [["insertText", "GET / HTTP/1.1\\r\n\\r\n"]]);
  assert.deepEqual([...tcp.decodeEditable(typed[0][1])], [...Buffer.from("GET / HTTP/1.1\r\n\r\n")]);
});
