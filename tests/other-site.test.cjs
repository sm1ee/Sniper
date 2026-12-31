const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
require("../web/at-once.js");
require("../web/around.js");
const { fits, open } = require("../web/other-site.js");

const read = (name) => fs.readFileSync(path.join(__dirname, name), "utf8");

test("it is offered for what got an answer of its own", () => {
  for (const [row, is] of [
    [{ method: "GET", status: 200, content_type: "application/json" }, true], [{ method: "GET", status: 204 }, true],
    [{ method: "GET", status: 200, content_type: "image/svg+xml" }, false], [{ method: "GET", status: 200, content_type: "text/css" }, false],
    [{ method: "GET", status: 101 }, true], [{ method: "GET", status: 302 }, false], [{ method: "HEAD", status: 200 }, false], [{ method: "POST", status: 200, content_type: "application/json" }, true],
    [{ method: "DELETE", status: 204 }, true], [{ method: "PUT", status: 403 }, false], [{ method: "OPTIONS", status: 200 }, false],
    [{ method: "GET" }, false], [null, false],
  ]) assert.equal(fits(row), is, JSON.stringify(row));
});

test("it leads to the finding, or to the request that shows why there is none", async () => {
  for (const [result, label, expected] of [
    [{ says: "Any site can read this answer.", finding: "f1", shown_by: "r9" }, "Open in Findings", ["finding", "f1"]],
    [{ says: "The answer is the same signed out.", shown_by: "r9" }, "Open in HTTP", ["row", "r9"]],
    [{ says: "None of 7 origins of another site is allowed." }, null, null],
  ]) {
    const { it, page } = await dialog(result);
    assert.deepEqual(page.lines(), ["GET /api/me", "At most 11 requests, one after the other."]);
    await page.submit();
    assert.deepEqual(it.asked, [true, false].map((preview) => (
      ["/api/access/other-site", { session_id: "s1", request: "r7", preview }])));
    assert.equal(page.lines()[1], result.says);
    assert.deepEqual(page.buttons(), ["Try again", "Close", ...(label ? [label] : [])]);
    if (label) page.click(label);
    assert.deepEqual(it.opened, expected);
  }
});

test("a write is counted apart, and the person can leave it out", async () => {
  const count = ({ ask_only: only }) => ({ method: "POST", path: "/api/me", asks: 6, planned: only ? 6 : 7, sign_in: "ada" });
  const { it, page } = await dialog({ says: "OPTIONS allows none of 6 origins of another site.", method: "POST" }, count);
  assert.deepEqual(page.lines(), ["POST /api/me", "OPTIONS 6 times, then the POST once at most, as ada."]);
  assert.equal(page.warning(), " This can change data.");
  const goes = "From another site it goes without the cookie project.";
  const { page: held } = await dialog({ says: "" }, (asked) => ({ ...count(asked), goes }));
  assert.equal(held.lines()[1], `OPTIONS 6 times, then the POST once at most, as ada. ${goes}`);
  const [box] = page.all("input");
  assert.equal(box.type, "checkbox");
  assert.equal(page.all("label")[0].children[1].textContent, "Leave the POST out");
  box.checked = true;
  await box.listeners.change();
  assert.equal(page.lines()[1], "OPTIONS 6 times at most, as ada.");
  assert.equal(page.warning(), undefined);
  await page.submit();
  assert.deepEqual(it.asked.map(([, asked]) => [asked.ask_only, asked.preview]), [[undefined, true], [true, true], [true, false]]);
  // The other way is there again, and says what goes out.
  assert.deepEqual(page.buttons(), ["Try again", "Close"]);
  box.checked = false;
  await box.listeners.change();
  assert.deepEqual(page.buttons(), ["Close", "Try"]);
  assert.equal(page.warning(), " This can change data.");
  // Of a GET there is nothing to choose.
  const get = await dialog({ says: "" });
  assert.deepEqual([get.page.all("input"), get.page.warning()], [[], undefined]);
});

// As much of a page as the dialog asks for.
class Node {
  constructor(tag) { Object.assign(this, { tag, children: [], listeners: {}, classList: { toggle() {} }, textContent: "" }); }
  // As in a page, a new text puts away what stood in the line.
  get textContent() { return this.text; }
  set textContent(text) { [this.text, this.children] = [text, []]; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute() {}
  addEventListener(kind, run) { this.listeners[kind] = run; }
  focus() {}
  all(tag) { return this.children.flatMap((child) => [...(child.tag === tag ? [child] : []), ...child.all(tag)]); }
}
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

async function dialog(result, count = () => ({ planned: 11 })) {
  const it = { asked: [], opened: null };
  let shown;
  open({
    document: { createElement: (tag) => new Node(tag) }, sessionId: () => "s1", newId: () => "run-1",
    request: async (to, { body }) => {
      const asked = JSON.parse(body);
      it.asked.push([to, asked]);
      return { ok: true, json: async () => ({ method: "GET", path: "/api/me", ...(asked.preview ? count(asked) : result) }) };
    },
    openDialog: (backdrop) => { shown = backdrop; return () => {}; },
    openRow: (id) => { it.opened = ["row", id]; },
    openFinding: (id) => { it.opened = ["finding", id]; },
  }, "r7");
  await settle();
  const all = (tag) => shown.all(tag);
  return { it, page: {
    all,
    warning: () => all("p")[1].all("span").find((part) => part.className === "recon-warning")?.textContent,
    lines: () => all("p").map((line) => line.textContent),
    buttons: () => all("button").map((button) => button.textContent),
    click: (label) => all("button").find((button) => button.textContent === label).listeners.click(),
    submit: async () => { all("form")[0].listeners.submit({ preventDefault() {} }); await settle(); },
  } };
}

test("the menu and a finding of the passive scan lead to it", () => {
  const app = read("../web/app.js"), page = read("../web/index.html");
  assert.ok(page.indexOf("/around.js") < page.indexOf("/other-site.js") && page.indexOf("/other-site.js") < page.indexOf("/app.js"));
  assert.match(page, /id="tryOtherSiteButton" data-action="try-other-site"/);
  assert.match(app, /action === "try-other-site"\) \{\s*SniperOtherSite\.open\(/);
  assert.match(app, /findingsDetailOtherSite\.hidden = cleared \|\| finding\.category !== "cors"/);
});
