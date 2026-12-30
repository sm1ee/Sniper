const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
require("../web/at-once.js");
require("../web/around.js");
const { fits, open } = require("../web/other-site.js");

const read = (name) => fs.readFileSync(path.join(__dirname, name), "utf8");

test("it is offered for a GET that got an answer of its own", () => {
  for (const [row, is] of [
    [{ method: "GET", status: 200, content_type: "application/json" }, true], [{ method: "GET", status: 204 }, true],
    [{ method: "GET", status: 200, content_type: "image/svg+xml" }, false], [{ method: "GET", status: 200, content_type: "text/css" }, false],
    [{ method: "GET", status: 101 }, true], [{ method: "GET", status: 302 }, false], [{ method: "HEAD", status: 200 }, false], [{ method: "POST", status: 200 }, false],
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

// As much of a page as the dialog asks for.
class Node {
  constructor(tag) { Object.assign(this, { tag, children: [], listeners: {}, classList: { toggle() {} }, textContent: "" }); }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute() {}
  addEventListener(kind, run) { this.listeners[kind] = run; }
  focus() {}
  all(tag) { return this.children.flatMap((child) => [...(child.tag === tag ? [child] : []), ...child.all(tag)]); }
}
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

async function dialog(result) {
  const it = { asked: [], opened: null };
  let shown;
  open({
    document: { createElement: (tag) => new Node(tag) }, sessionId: () => "s1", newId: () => "run-1",
    request: async (to, { body }) => {
      const asked = JSON.parse(body);
      it.asked.push([to, asked]);
      return { ok: true, json: async () => ({ method: "GET", path: "/api/me", ...(asked.preview ? { planned: 11 } : result) }) };
    },
    openDialog: (backdrop) => { shown = backdrop; return () => {}; },
    openRow: (id) => { it.opened = ["row", id]; },
    openFinding: (id) => { it.opened = ["finding", id]; },
  }, "r7");
  await settle();
  const all = (tag) => shown.all(tag);
  return { it, page: {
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
