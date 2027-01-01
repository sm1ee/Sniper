const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
require("../web/at-once.js");
const { METHODS, changeLine, finding, open, resultLine, rowLabels, typed } = require("../web/check-change.js");

const read = (name) => fs.readFileSync(path.join(__dirname, name), "utf8");
const plain = (value) => JSON.parse(JSON.stringify(value));
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

const sent = [
  { does: "look", request: "r1", number: 11, status: 200 },
  { does: "look", request: "r2", number: 12, status: 200 },
  { does: "write", request: "r3", number: 13, status: 404 },
  { does: "look", request: "r4", number: 14, status: 200 },
];
const changed = { verdict: "changed", changes: [{ at: "status", old: '"open"', new: '"cancelled"' }], more: 0, sent };

test("the result names the old value and the new one, and each row", () => {
  assert.equal(resultLine(changed), "Changed");
  assert.equal(resultLine({ verdict: "refused" }), "Refused");
  assert.equal(resultLine({ verdict: "unclear", why: "A list has another order" }), "Unclear: A list has another order");
  assert.equal(resultLine({ verdict: "not_sent", why: "Not sent: the owner's GET answers 401." }), "Not sent: the owner's GET answers 401.");
  const renewed = "The GET went out with the sign-in that ada has now.";
  assert.equal(resultLine({ verdict: "changed", renewed }), `Changed. ${renewed}`);
  assert.equal(resultLine({ verdict: "not_sent", why: "Not sent: no answer.", renewed }), `Not sent: no answer. ${renewed}`);
  // As another site it is told and not judged.
  const why = "The write answers 200.", went = "It went without x-team, and as text/plain.";
  assert.equal(resultLine({ verdict: "sent", why, went: "" }), why);
  assert.equal(resultLine({ verdict: "sent", why, went, renewed }), `${why} ${went} ${renewed}`);
  assert.equal(changeLine(changed.changes[0]), 'status: "open" → "cancelled"');
  assert.equal(changeLine({ at: "stock", old: "497", new: "96", by_itself: "-1" }), "stock: 497 → 96, by itself -1 each time");
  assert.equal(changeLine({ at: "orders[0]", new: "{}" }), "orders[0]: {} is new");
  assert.equal(changeLine({ at: "", old: "[]" }), "body: [] is gone");
  assert.deepEqual(rowLabels(sent), ["Look 1 · 200", "Look 2 · 200", "Write · 404", "Look 3 · 200"]);
  assert.deepEqual(rowLabels([{ does: "write" }]), ["Write · no answer"]);
  assert.deepEqual(finding({ ...changed, more: 3 }, "PATCH http://shop.example.com/orders/7?token=abc", " as user B"), {
    title: "PATCH http://shop.example.com/orders/7 takes effect as user B",
    severity: "high",
    note: 'status: "open" → "cancelled"\n3 more\nWrite: #13. Looks: #11, #12, #14.',
  });
  // How bad it is the person says.
  assert.deepEqual(finding({ ...changed, verdict: "sent", why, went }, "POST http://shop.example.com/orders/7", ""), {
    title: "Any site can make this change",
    note: `${why}\nstatus: "open" → "cancelled"\n${went}\nWrite: #13. Looks: #11, #12, #14.`,
  });
  // Not any, where the write has what such a page cannot know.
  for (const [needs, says] of [
    ['"current_password"', '"current_password" went out with its value and was not tried without it.'],
    ['"to", "a.b"', '"to", "a.b" went out with their values and were not tried without them.'],
    ["part 2 of the path", "Another site has to know part 2 of the path."],
    ['part 2 of the path, "a.b"', 'Another site has to know part 2 of the path. "a.b" went out with its value and was not tried without it.'],
  ]) {
    const { title } = finding({ ...changed, verdict: "sent", why: `${why} ${says}`, went }, "", "");
    assert.equal(title, `Any site that knows ${needs} can make this change`);
  }
});

// As much of a page as the dialog asks for.
class Node {
  constructor(tag) { Object.assign(this, { tag, children: [], listeners: {}, classes: new Set(), textContent: "", value: "" }); }
  get classList() { return { toggle: (name, on) => this.classes[on ? "add" : "delete"](name) }; }
  // As in a page, a new text puts away what stood in the line.
  get textContent() { return this.text; }
  set textContent(text) { [this.text, this.children] = [text, []]; }
  append(...nodes) { this.children.push(...nodes); }
  // What leaves the page loses the focus, also when it comes back at once.
  replaceChildren(...nodes) {
    if (this.children.includes(Node.focused)) Node.focused = null;
    this.children = nodes;
  }
  setAttribute() {}
  addEventListener(kind, run) { this.listeners[kind] = run; }
  focus() { Node.focused = this; }
  all(tag) { return this.children.flatMap((child) => [...(child.tag === tag ? [child] : []), ...child.all(tag)]); }
}

const looks = [
  { request: "r9", number: 9, path: "/orders/7?full=1", owner: "user B" },
  { request: "r8", number: 8, path: "/orders/7", owner: "user A" },
  { request: "r7", number: 7, path: "/orders" },
];
const plan = (asked) => ({
  accounts: ["user A", "user B"], carries: "user A", planned: 5,
  looks: looks.filter((look) => !asked.as || look.owner !== asked.as),
});

async function dialog(answer, preview = plan) {
  const it = { asked: [], opened: [], found: [], runs: [], ids: 0, closes: 0 };
  open({
    document: { createElement: (tag) => new Node(tag) },
    sessionId: () => "s1",
    newId: () => `run-${it.ids += 1}`,
    request: async (to, { method, headers, body, signal }) => {
      // How far a run is, and Stop.
      if (to.startsWith("/api/access/runs/")) {
        it.runs.push([method, to]);
        if (method === "POST") it.stopped();
        return { ok: true, json: async () => ({ sent: 42, waits: false }) };
      }
      const asked = JSON.parse(body);
      it.asked.push([to, asked]);
      it.run = headers["x-sniper-run"];
      it.signal = signal;
      const given = await (asked.preview ? preview : answer)(asked, signal);
      return given.ok === undefined ? { ok: true, status: 200, json: async () => given } : given;
    },
    openDialog: (backdrop, onClose) => {
      it.page = backdrop;
      return it.close = () => { it.closes += 1; onClose(); };
    },
    openRow: (id) => it.opened.push(id),
    askForFinding: (...what) => it.found.push(what),
  }, { send: { request: { method: "PATCH" }, source_transaction_id: "r0" }, summary: "PATCH http://shop.example.com/orders/7" });
  await settle();
  [it.as, it.look, it.leave] = it.page.all("select");
  it.button = (label) => it.page.all("button").find((button) => button.textContent === label);
  it.says = () => it.page.all("p")[1];
  it.warning = () => it.says().all("span").find((part) => part.className === "recon-warning")?.textContent;
  it.choices = (list) => list.all("option").map((option) => option.textContent);
  it.submit = async () => { it.page.all("form")[0].listeners.submit({ preventDefault() {} }); await settle(); };
  return it;
}

test("it starts with another account than the request's, and with a look at what is not that account's", async () => {
  const it = await dialog(() => changed);
  assert.deepEqual(it.choices(it.as), ["user A", "user B", "Signed out", "As written"]);
  assert.equal(it.as.value, "as:user B");
  assert.deepEqual(it.choices(it.look), ["#8 /orders/7 · user A", "#7 /orders"]);
  assert.equal(it.says().textContent, "At most 5 requests.");
  assert.equal(it.warning(), " This can change data.");
  assert.equal(it.button("Send").disabled, false);
  assert.ok(it.asked.every(([, asked]) => asked.preview));

  it.look.value = "r7";
  it.as.value = "written";
  await it.as.listeners.change();
  const asks = { session_id: "s1", request: { method: "PATCH" }, source_transaction_id: "r0", preview: true };
  assert.deepEqual(it.asked.slice(-2).map(([, asked]) => asked), [asks, { ...asks, look: "r7" }]);
  // The one that was chosen stays while it is there.
  assert.equal(it.look.value, "r7");
  it.as.value = "signed-out";
  await it.as.listeners.change();
  assert.equal(it.asked.at(-1)[1].signed_out, true);
});

// The list that was changed went off while the server counted, and the keyboard
// was out of the window after each choice.
test("the list in hand stays on while the requests are counted", async () => {
  const waiting = [];
  let first = 2;
  const it = await dialog(() => changed, (asked) => (first-- > 0 ? plan(asked) : new Promise((done) => waiting.push(() => done(plan(asked))))));
  const off = () => [it.as.disabled, it.look.disabled, it.button("Send").disabled];
  const answers = async () => { while (waiting.length) { waiting.shift()(); await settle(); } };
  assert.deepEqual(off(), [false, false, false]);
  it.as.value = "signed-out";
  it.as.listeners.change();
  // Which looks there are is not known until then.
  assert.deepEqual(off(), [false, true, true]);
  await answers();
  assert.deepEqual(off(), [false, false, false]);
  it.look.value = "r7";
  it.look.listeners.change();
  assert.deepEqual(off(), [false, false, true]);
  // Another choice meanwhile is the one that counts.
  it.as.value = "written";
  it.as.listeners.change();
  waiting.shift()();
  await settle();
  assert.deepEqual(off(), [false, true, true]);
  await answers();
  assert.deepEqual([...off(), it.look.value], [false, false, false, "r7"]);
});

// All of GraphQL has one path.
test("a query of GraphQL is offered by its name", async () => {
  const look = { request: "r5", number: 5, path: "/graphql", operation: "query Member", owner: "user A" };
  const it = await dialog(() => changed, () => ({ ...plan({}), looks: [look] }));
  assert.deepEqual(it.choices(it.look), ["#5 query Member · user A"]);
});

// The balance that a transfer changes is at another address than the transfer.
test("where no address shows it the person chooses what does", async () => {
  const no_look = "HTTP has no request that reads this. Open the page that does, then try again.";
  const it = await dialog(() => changed, (asked) => ({ ...plan(asked), looks: [], others: looks.slice(1), no_look }));
  assert.deepEqual(it.choices(it.look), ["Choose…", "#8 /orders/7 · user A", "#7 /orders"]);
  assert.equal(it.says().textContent, "Choose a request that shows the change.");
  // None of them is right by itself.
  assert.deepEqual([it.look.value, it.button("Send").disabled], ["", true]);
  await it.submit();
  assert.ok(it.asked.every(([, asked]) => asked.preview));
  it.look.value = "r7";
  await it.look.listeners.change();
  assert.equal(it.button("Send").disabled, false);
  assert.equal(it.says().textContent, "At most 5 requests.");
  await it.submit();
  assert.equal(it.asked.at(-1)[1].look, "r7");
});

test("the write goes out once, and what it changed opens and becomes a finding", async () => {
  const it = await dialog(() => changed);
  await it.submit();
  assert.deepEqual(it.asked.at(-1), ["/api/access/change", {
    session_id: "s1", request: { method: "PATCH" }, source_transaction_id: "r0", as: "user B", look: "r8",
  }]);
  assert.equal(it.says().textContent, "Changed");
  assert.equal(it.warning(), undefined);
  assert.deepEqual(it.page.all("li").map((line) => line.textContent), ['status: "open" → "cancelled"']);
  // A second press where Send was must not send it again.
  assert.equal(it.button("Send"), undefined);
  const buttons = it.page.all("button").map((button) => button.textContent);
  assert.deepEqual(buttons.slice(-3), ["Send again", "Close", "Add finding…"]);
  assert.equal(it.as.disabled && it.look.disabled, true);
  assert.equal(Node.focused.textContent, "Close");
  it.button("Write · 404").listeners.click();
  assert.deepEqual([it.opened, it.closes], [["r3"], 0]);
  it.button("Add finding…").listeners.click();
  assert.equal(it.found[0][0], "r3");
  assert.equal(it.found[0][1].title, "PATCH http://shop.example.com/orders/7 takes effect as user B");
});

test("another site is offered where a page of one can send it, and the person says whether it is a finding", async () => {
  const held = "The cookie sid is SameSite=Lax, so a browser does not send it from another site.";
  let refuses = null;
  const why = 'The write answers 200. "_token" went out with its value and was not tried without it.';
  let changes = changed.changes;
  const it = await dialog(() => ({ ...changed, changes, verdict: "sent", why, went: "It went as text/plain." }),
    (asked) => (asked.another_site && refuses ? { ok: false, status: 400, text: async () => refuses } : {
      ...plan(asked), another_site: true, fields: asked.another_site ? undefined : [{ name: "role", value: "user" }],
      goes: asked.another_site ? "It goes without x-team." : null,
    }));
  const also = it.page.all("div").find((node) => node.className === "check-change-also");
  const [alsoField] = it.page.all("details");
  assert.ok(alsoField.children.includes(also));
  assert.equal(alsoField.hidden, false);
  assert.deepEqual(it.choices(it.as), ["user A", "user B", "Signed out", "As written", "Another site"]);
  refuses = held;
  it.as.value = "another-site";
  await it.as.listeners.change();
  assert.equal(it.says().textContent, held);
  assert.equal(alsoField.hidden, true, "there is nothing to add them to");
  await it.submit();
  assert.ok(it.asked.every(([, asked]) => asked.preview), "nothing goes out that a browser holds back");

  refuses = null;
  await it.as.listeners.change();
  // What it does without can be what the write is about.
  assert.equal(it.says().textContent, "At most 5 requests. It goes without x-team.");
  assert.equal(it.warning(), " This can change data.");
  await it.submit();
  assert.deepEqual(it.asked.at(-1)[1], {
    session_id: "s1", request: { method: "PATCH" }, source_transaction_id: "r0", another_site: true, look: "r8",
  });
  assert.equal(it.says().textContent, `${why} It went as text/plain.`);
  assert.deepEqual(it.page.all("li").map((line) => line.textContent), ['status: "open" → "cancelled"']);
  assert.equal(it.button("Add finding…").className, "secondary-action");
  it.button("Add finding…").listeners.click();
  assert.deepEqual([it.found[0][0], it.found[0][1].title, it.closes], ["r3", 'Any site that knows "_token" can make this change', 1]);
  // Where nothing changed there is nothing to say.
  changes = [];
  await it.submit();
  assert.equal(it.button("Add finding…"), undefined);
});

// What the write has, as the server lists it, and what it says of the one left out.
const without = (asked) => ({
  ...plan(asked),
  another_site: true,
  fields: [{ name: "role", value: "user" }],
  goes: asked.leave_out && `Without ${asked.leave_out} it can change more than the one thing.`,
  can_leave_out: [
    { name: "csrf (body)", in: "body" },
    { name: "id", in: "query" },
    ...(asked.another_site ? [] : [{ name: "csrf (cookie)", in: "cookie" }]),
  ],
});

test("one thing of the write is left out, and the window says before what that can do", async () => {
  const it = await dialog(() => ({ ...changed, went: "It went without csrf (body)." }), without);
  const field = (label) => it.page.all("label").find((node) => node.children[0].textContent === label);
  const also = it.page.all("details")[0];
  assert.deepEqual(it.choices(it.leave), ["Nothing", "csrf (body)", "id", "csrf (cookie)"]);
  assert.deepEqual(it.leave.all("optgroup").map((group) => group.label), ["Body", "Query", "Cookies"]);
  assert.equal(field("Leave out").hidden, false);
  assert.equal(it.says().textContent, "At most 5 requests.");

  // One or the other.
  const [box] = it.page.all("input");
  box.checked = true;
  box.listeners.change();
  assert.equal(field("Leave out").hidden, true);
  box.checked = false;
  box.listeners.change();
  it.leave.value = "csrf (body)";
  await it.leave.listeners.change();
  assert.equal(also.hidden, true);
  assert.equal(it.asked.at(-1)[1].leave_out, "csrf (body)");
  assert.equal(it.says().textContent, "At most 5 requests. Without csrf (body) it can change more than the one thing.");
  assert.equal(it.warning(), " This can change data.");

  // It stays with another account, and goes where that one cannot leave it out.
  it.as.value = "signed-out";
  await it.as.listeners.change();
  assert.equal(it.leave.value, "csrf (body)");
  assert.match(it.says().textContent, /Without csrf \(body\)/);
  it.leave.value = "csrf (cookie)";
  it.as.value = "another-site";
  await it.as.listeners.change();
  assert.deepEqual([it.leave.value, it.says().textContent], ["", "At most 5 requests."]);

  it.as.value = "as:user B";
  await it.as.listeners.change();
  it.leave.value = "csrf (body)";
  await it.leave.listeners.change();
  await it.submit();
  const sends = it.asked.map(([, asked]) => asked).filter((asked) => !asked.preview);
  assert.equal(sends.length, 1);
  assert.deepEqual([sends[0].leave_out, sends[0].also], ["csrf (body)", undefined]);
  assert.equal(it.says().textContent, "Changed. It went without csrf (body).");
  it.button("Add finding…").listeners.click();
  const [, found] = it.found[0];
  assert.equal(found.title, "PATCH http://shop.example.com/orders/7 takes effect without csrf (body) as user B");
  assert.equal(found.severity, "high");
  assert.match(found.note, /\nIt went without csrf \(body\)\.\nWrite: #13/);
  // How bad it is that nobody asks for a field the person says.
  assert.equal(finding(changed, "PATCH http://shop.example.com/orders/7", "", "price").severity, undefined);
});

test("nothing goes out while the server cannot say without what", async () => {
  const it = await dialog(() => changed, (asked) => (asked.leave_out
    ? { ok: false, status: 400, text: async () => "Without sid nothing signs it in. Send it signed out." }
    : without(asked)));
  it.leave.value = "id";
  await it.leave.listeners.change();
  assert.equal(it.says().textContent, "Without sid nothing signs it in. Send it signed out.");
  assert.equal(it.button("Send").disabled, true);
  it.leave.value = "";
  await it.leave.listeners.change();
  assert.equal(it.button("Send").disabled, false);
  const none = await dialog(() => changed);
  assert.equal(none.page.all("label").find((node) => node.children[0].textContent === "Leave out").hidden, true);
});

test("as another site the same goes once more without what was not tried", async () => {
  const told = { ...changed, verdict: "sent", why: 'The write answers 200. "csrf" went out with its value and was not tried without it.', went: "" };
  let names = ["csrf (body)", "id"];
  const it = await dialog((asked) => (asked.leave_out ? { ...changed, verdict: "sent", why: "The write answers 200.", went: "It went without csrf (body)." }
    : { ...told, not_tried_without: names }), without);
  it.as.value = "another-site";
  await it.as.listeners.change();
  await it.submit();
  const buttons = () => it.page.all("button").map((button) => button.textContent).filter((label) => !/^(Look|Write)/.test(label));
  assert.deepEqual(buttons(), ["Send again", "Close", "Leave out…", "Add finding…"]);
  // Of several the person chooses.
  await it.button("Leave out…").listeners.click();
  assert.deepEqual([it.leave.value, Node.focused, it.leave.disabled], ["", it.leave, false]);
  names = ["csrf (body)"];
  await it.submit();
  await it.button("Leave out…").listeners.click();
  // Nothing went, and Send is next.
  assert.equal(it.asked.at(-1)[1].preview, true);
  assert.equal(it.leave.value, "csrf (body)");
  // The first write has set what this one would.
  assert.equal(it.says().textContent, "At most 5 requests. Without csrf (body) it can change more than the one thing. Its values stand there now: type others in the tab first.");
  assert.deepEqual([Node.focused, it.button("Send").disabled], [it.button("Send"), false]);
  assert.deepEqual(buttons(), ["Cancel", "Send"]);
  await it.submit();
  const { leave_out, another_site, preview } = it.asked.at(-1)[1];
  assert.deepEqual([leave_out, another_site, preview], ["csrf (body)", true, undefined]);
  assert.equal(it.says().textContent, "The write answers 200. It went without csrf (body).");
  it.button("Add finding…").listeners.click();
  assert.equal(it.found[0][1].title, "Any site can make this change");
});

test("after its end the same check starts again in the same window", async () => {
  let answer = changed;
  const it = await dialog(() => answer);
  await it.submit();
  answer = { verdict: "not_sent", why: "Not sent: the owner's GET answers 401.", changes: [], more: 0, sent: sent.slice(0, 1) };
  const again = it.submit();
  assert.equal(it.says().textContent, "0 of at most 5 requests");
  assert.deepEqual(it.page.all("button").map((button) => button.textContent), ["Stop", "Send"]);
  assert.equal(it.page.all("ul")[0].hidden, true, "what the last one found is not told of this one");
  await again;
  assert.deepEqual(it.asked.at(-1), it.asked.at(-2));
  assert.equal(it.says().textContent, answer.why);
  // This one wrote nothing, so another account can be chosen for the next.
  assert.deepEqual([it.button("Send").disabled, it.as.disabled, it.closes], [false, false, 0]);
});

const fields = [{ name: "is_admin", value: false }, { name: "role", value: "member" }, { name: "id", value: 7 }];

test("fields that the look shows go with the write where they are ticked and have another value", async () => {
  const taken = { ...changed, changes: [{ at: "role", old: '"member"', new: '"admin"' }], set: ["role"] };
  const it = await dialog(() => taken, (asked) => ({ ...plan(asked), fields: asked.look === "r7" ? fields.slice(1) : fields }));
  const list = () => it.page.all("div").find((node) => node.className === "check-change-also");
  const rows = () => {
    const [labels, inputs] = [0, 1].map((at) => list().children.filter((_, index) => index % 2 === at));
    return labels.map((label, index) => ({ name: label.all("span")[0].textContent, box: label.all("input")[0], input: inputs[index] }));
  };
  const said = () => rows().map(({ name, box, input }) => `${box.checked ? "x" : "-"} ${name}=${input.value}`);
  assert.deepEqual(said(), ["- is_admin=false", "- role=member", "- id=7"]);
  // Few checks need them, and they made the window twice as tall.
  const [fold] = it.page.all("details");
  assert.deepEqual([fold.children[0].tag, fold.children[0].textContent, !!fold.open], ["summary", "Also send", false]);

  // The value that stands there would show nothing.
  rows()[1].box.checked = true;
  await it.submit();
  assert.equal(it.says().textContent, "Type another value for role.");
  assert.equal(Node.focused, rows()[1].input);
  assert.equal(fold.open, true, "what it asks for is in view");
  assert.ok(it.asked.every(([, asked]) => asked.preview));

  // A script has no such number, and would send another one.
  rows()[1].box.checked = false;
  rows()[2].box.checked = true;
  rows()[2].input.value = "1234567890123456789";
  await it.submit();
  assert.equal(it.says().textContent, "id has too many digits. Send it with sniper-cli.");
  assert.ok(it.asked.every(([, asked]) => asked.preview));
  [rows()[2].box.checked, rows()[2].input.value] = [false, "7"];

  // To type is to tick, and another look keeps it.
  rows()[1].box.checked = false;
  rows()[1].input.value = "admin";
  rows()[1].input.listeners.input();
  it.look.value = "r7";
  await it.look.listeners.change();
  assert.equal(it.asked.at(-1)[1].look, "r7");
  assert.deepEqual(said(), ["x role=admin", "- id=7"]);
  await it.submit();
  assert.deepEqual([it.asked.at(-1)[1].also, it.asked.at(-1)[1].preview], [{ role: "admin" }, undefined]);
  assert.equal(it.says().textContent, "Changed");
  it.button("Add finding…").listeners.click();
  assert.equal(it.found[0][1].title, "PATCH http://shop.example.com/orders/7 sets role as user B");
});

test("a field is shown with the place where it goes, and is sent by its name", async () => {
  const it = await dialog(() => changed, (asked) => ({ ...plan(asked), fields: [{ name: "role", value: "member", at: "user.role" }] }));
  const [label, input] = it.page.all("div").find((node) => node.className === "check-change-also").children;
  assert.equal(label.all("span")[0].textContent, "user.role");
  input.value = "admin";
  input.listeners.input();
  await it.submit();
  assert.deepEqual(it.asked.at(-1)[1].also, { role: "admin" });
});

test("a ticked field is looked for on the own page of who sends it, unless another was chosen", async () => {
  const own = { request: "r5", number: 5, path: "/orders/7", owner: "user B" };
  const it = await dialog(() => changed, (asked) => ({ ...plan(asked), fields, also_look: own }));
  const [, , label, input] = it.page.all("div").find((node) => node.className === "check-change-also").children;
  const box = label.all("input")[0];
  const tick = (on) => { box.checked = on; box.listeners.change(); };
  const fold = it.page.all("summary")[0];
  assert.equal(it.look.value, "r8");
  tick(true);
  assert.equal(it.look.value, "r5");
  assert.equal(fold.textContent, "Also send: role", "what goes out is said also while it is folded");
  assert.ok(it.look.children.some((one) => one.value === "r5"));
  tick(false);
  assert.equal(it.look.value, "r8");
  assert.equal(fold.textContent, "Also send");
  input.value = "admin";
  input.listeners.input();
  assert.equal(it.look.value, "r5");
  // What the person chose stays.
  it.look.value = "r7";
  await it.look.listeners.change();
  tick(false);
  tick(true);
  assert.equal(it.look.value, "r7");
});

test("a look that was chosen by itself stays while it is listed", async () => {
  const it = await dialog(() => changed, (asked) => ({ ...plan(asked), fields }));
  assert.equal(it.look.value, "r8");
  // The newest is a page of user B, and this goes out as user A.
  it.as.value = "written";
  await it.as.listeners.change();
  assert.equal(it.look.value, "r8");
  assert.equal(it.asked.at(-1)[1].look, "r8", "the fields are of that look");
  it.as.value = "as:user A";
  await it.as.listeners.change();
  assert.equal(it.look.value, "r9");
});

test("a field without a value starts empty, and takes whatever is typed", async () => {
  const it = await dialog(() => changed, (asked) => ({ ...plan(asked), fields: [{ name: "role" }] }));
  const [label, input] = it.page.all("div").find((node) => node.className === "check-change-also").children;
  assert.equal(input.value, "");
  label.all("input")[0].checked = true;
  await it.submit();
  assert.equal(it.says().textContent, "Type another value for role.");
  input.value = "admin";
  await it.submit();
  assert.deepEqual(it.asked.at(-1)[1].also, { role: "admin" });
});

test("a typed value keeps the kind of the one that is shown", () => {
  for (const [text, was, value] of [
    ["admin", "member", "admin"], ["7", "3", "7"], ["true", false, true], ["0.01", 10, 0.01],
    ['["a"]', [], ["a"]], ["pro", null, "pro"], ["", 7, ""],
    ["admin", undefined, "admin"], ["7", undefined, 7],
  ]) assert.deepEqual(typed(text, was), value);
});

test("without such a field there is nothing to tick", async () => {
  const it = await dialog(() => changed);
  assert.equal(it.page.all("details")[0].hidden, true);
  await it.submit();
  assert.equal("also" in it.asked.at(-1)[1], false);
});

test("only a change is offered as a finding, and what did not go out can be sent again", async () => {
  const refused = await dialog(() => ({ verdict: "refused", changes: [], more: 0, sent }));
  await refused.submit();
  assert.equal(refused.says().textContent, "Refused");
  assert.equal(refused.button("Add finding…"), undefined);
  assert.equal(refused.button("Send"), undefined);

  const why = "Not sent: the owner's GET answers 401.";
  const stopped = await dialog(() => ({ verdict: "not_sent", why, changes: [], more: 0, sent: sent.slice(0, 1) }));
  await stopped.submit();
  assert.equal(stopped.says().textContent, why);
  assert.equal(stopped.button("Send").disabled, false);

  const wrong = await dialog(() => ({ ok: false, status: 400, text: async () => "This request has no host." }));
  await wrong.submit();
  assert.equal(wrong.says().textContent, "This request has no host.");
  assert.equal(wrong.button("Send").disabled, false);

  // Nobody knows whether the write went.
  const broke = await dialog(() => { throw new Error("The connection was lost."); });
  await broke.submit();
  assert.equal(broke.says().textContent, "The connection was lost.");
  assert.equal(broke.button("Send"), undefined);
});

test("without a GET that shows it nothing goes out, and a closed dialog ends the check", async () => {
  const nothing = "HTTP has no request that reads this. Open the page that does, then try again.";
  const none = await dialog(() => changed, () => ({ accounts: [], planned: 5, looks: [], no_look: nothing }));
  assert.equal(none.as.value, "written");
  assert.equal(none.says().textContent, nothing);
  assert.equal(none.button("Send").disabled, true);
  await none.submit();
  assert.ok(none.asked.every(([, asked]) => asked.preview));

  const it = await dialog((_asked, signal) => new Promise((_, failed) => {
    signal.addEventListener("abort", () => failed(new Error("aborted")));
  }));
  await it.submit();
  assert.equal(it.says().textContent, "0 of at most 5 requests");
  const { length } = it.asked;
  await it.submit();
  assert.equal(it.asked.length, length);
  it.close();
  await settle();
  assert.equal(it.signal.aborted, true);
  assert.equal(it.says().textContent, "0 of at most 5 requests");
});

// The person has to know whether the write went out.
test("after Stop the window says what went, and the write goes again only if it did not", async () => {
  for (const [verdict, why, went, offers] of [
    ["not_sent", "Not sent: it was stopped.", 2, true],
    ["unclear", "Stopped after 3 requests", 3, false],
  ]) {
    let done;
    const it = await dialog(() => new Promise((answer) => { done = answer; }));
    it.stopped = () => done({ verdict, why, changes: [], more: 0, sent: sent.slice(0, went) });
    await it.submit();
    assert.equal(Node.focused?.textContent, "Stop", "what had the focus is off, and Stop is what is left to press");
    it.button("Stop").listeners.click();
    assert.equal(it.says().textContent, "Stopping…");
    await settle();
    assert.deepEqual(it.runs, [["POST", `/api/access/runs/${it.run}`]]);
    assert.equal(it.says().textContent, resultLine({ verdict, why }));
    assert.deepEqual([it.signal.aborted, it.closes, !!it.button("Send"), !!it.button("Write · 404")], [false, 0, offers, !offers]);
    assert.equal(Node.focused?.textContent, "Close");
    it.button("Close").listeners.click();
    assert.equal(it.closes, 1);
  }
});

// It said that HTTP has no GET of it, beside those that the choice before had.
test("an account that would look at its own is told to choose another", async () => {
  const own = "HTTP has only user A's own requests that read this. Send it as another account.";
  const it = await dialog(() => changed, (asked) => {
    const all = plan(asked);
    return asked.as === "user A" ? { ...all, looks: [], no_look: own } : { ...all, no_look: null };
  });
  assert.equal(it.says().textContent, "At most 5 requests.");
  assert.equal(it.warning(), " This can change data.");
  it.as.value = "as:user A";
  await it.as.listeners.change();
  assert.equal(it.says().textContent, own);
  assert.equal(it.button("Send").disabled, true);
});

test("Replay offers it for a request that can change something", () => {
  const menus = [], opened = [];
  let tab;
  const { showReplaySendMenu } = loadFunctions(["showReplaySendMenu"], {
    SniperCheckChange: { METHODS }, els: {}, getActiveReplayTab: () => tab,
    showChoiceMenu: (_button, [{ rows }]) => menus.push(rows),
    checkReplayTabChange: (it) => opened.push(it), sendReplayTabsAtOnce() {},
    SniperCheckToken: { fits: (row) => !!row?.has_jwt }, earlierReplaySend: (it) => (it.edited ? it : null),
  });
  for (const [text, offers] of [
    ["PATCH /orders/7 HTTP/1.1", true], ["\r\nDELETE /orders/7", true], ["GET /orders/7 HTTP/1.1", false], ["", false],
  ]) {
    tab = { requestText: text };
    showReplaySendMenu({ stopPropagation() {} });
    assert.deepEqual(plain(menus.at(-1)).map((row) => row.label), ["Send at once…", ...(offers ? ["Check change…"] : [])], text);
  }
  menus[0][1].pick();
  assert.equal(opened.length, 1);
  // The token is that of the request as it went out, so not after an edit.
  for (const [edited, offers] of [[false, true], [true, false]]) {
    tab = { requestText: "GET /me", responseRecord: { has_jwt: true }, edited };
    showReplaySendMenu({ stopPropagation() {} });
    assert.deepEqual(plain(menus.at(-1)).map((row) => row.label), ["Send at once…", ...(offers ? ["Check token…"] : [])]);
  }
});

test("the request goes as the tab has it, to its target", () => {
  const opened = [], toasts = [];
  const tab = { requestText: "/a", sourceTransactionId: "r1", httpVersionMode: "HTTP/2" };
  const { checkReplayTabChange } = loadFunctions(["checkReplayTabChange", "replayTabSend", "replaySendLine", "replayDialogHost"], {
    SniperCheckChange: { open: (app, what) => opened.push([app, what]) }, document: {}, currentSessionId() {}, generateUuid() {}, jumpToTransaction() {}, askForFinding() {},
    createDefaultEditableRequest: () => ({}), openOneUseDialog() {}, fetch() {},
    parseEditableRawRequest: (text) => ({ scheme: "https", host: "shop.example.com", method: "PUT", path: text, preview_truncated: text === "/cut" }),
    getRepeaterTargetConfig: (it) => it.target, replayTargetOverridePayload: (_tab, _request, target) => target || null,
    replayEffectiveHttpVersion: (_request, _text, mode) => mode, joinAuthority: (host, port) => `${host}:${port}`,
    showToast: (text) => toasts.push(text), getActiveReplayTab: () => null, replayTargetFieldsAreValid: () => true,
  });
  checkReplayTabChange(tab);
  const [app, what] = opened[0];
  assert.equal(what.summary, "PUT https://shop.example.com/a");
  assert.deepEqual(plain(what.send), {
    request: { scheme: "https", host: "shop.example.com", method: "PUT", path: "/a", preview_truncated: false },
    target: null, source_transaction_id: "r1", http_version: "HTTP/2",
  });
  assert.equal(typeof app.askForFinding, "function");
  checkReplayTabChange({ ...tab, requestText: "/cut" });
  assert.equal(opened.length, 1);
  assert.match(toasts[0], /preview-truncated/);
});

test("the page loads the script before the app, and nothing captured becomes markup", () => {
  const html = read("../web/index.html");
  const at = (name) => html.indexOf(`src="/${name}"`);
  assert.ok(at("at-once.js") > 0 && at("check-change.js") > at("at-once.js") && at("check-change.js") < at("app.js"));
  assert.doesNotMatch(read("../web/check-change.js"), /innerHTML|insertAdjacentHTML/);
  assert.match(read("../src/api.rs"), /\.route\("\/check-change\.js", script!\("check-change\.js"\)\)/);
});
