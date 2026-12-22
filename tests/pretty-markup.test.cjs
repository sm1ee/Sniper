// Pretty laid out JSON only; minified HTML, as a Next.js page ships it, stayed
// one line. HTML and XML now get one tag or text run per line, indented.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const c = loadFunctions(["prettyFormat", "prettyJsonText", "prettyMarkup", "markupTagEnd"]);
const HEAD = "HTTP/1.1 200\ncontent-type: text/html; charset=utf-8";
const html = (body, extra = {}) => c.prettyFormat(`${HEAD}\n\n${body}`, { content_type: "text/html; charset=utf-8", body_encoding: "utf8", ...extra });

test("minified HTML is laid out one tag or text per line, by depth", () => {
  const page = '<!DOCTYPE html><html lang="ko"><head><meta charSet="utf-8"/><title>Guide</title></head>'
    + '<body><div hidden=""><!--$--></div><a href="/gift" title="a > b">Gift</a><br><p>One <b>two</b></p></body></html>';
  assert.equal(html(page), `${HEAD}\n\n${[
    "<!DOCTYPE html>",
    '<html lang="ko">',
    "  <head>",
    '    <meta charSet="utf-8"/>',
    "    <title>",
    "      Guide",
    "    </title>",
    "  </head>",
    "  <body>",
    '    <div hidden="">',
    "      <!--$-->",
    "    </div>",
    '    <a href="/gift" title="a > b">',
    "      Gift",
    "    </a>",
    "    <br>",
    "    <p>",
    "      One",
    "      <b>",
    "        two",
    "      </b>",
    "    </p>",
    "  </body>",
    "</html>",
  ].join("\n")}`);
});

test("script, style, pre and textarea keep their contents as sent", () => {
  const shown = html('<div><script>if (a < b && c > d) { x("</p>") }</script><pre>  keep\n    this</pre><style>a>b{c:d}</style></div>');
  assert.match(shown, /\n    if \(a < b && c > d\) \{ x\("<\/p>"\) \}\n/);
  assert.match(shown, /\n  keep\n    this\n/);
  assert.match(shown, /\n    a>b\{c:d\}\n/);
  assert.match(shown, /\n  <\/script>\n  <pre>\n/);
});

test("a < in text is text, and the truncation notice stays last and unindented", () => {
  assert.match(html("<p>a < b</p>"), /\n<p>\n  a < b\n<\/p>$/);
  assert.match(html("<div><p>cut", { preview_truncated: true }) + "", /<p>\n    cut/);
  const cut = c.prettyFormat(`${HEAD}\n\n<div><p>cut\n\n[preview truncated]`, { content_type: "text/html", body_encoding: "utf8", preview_truncated: true });
  assert.ok(cut.endsWith("\n    cut\n\n[preview truncated]"), cut);
});

test("XML is laid out too, where link is not an empty element", () => {
  const shown = c.prettyFormat('HTTP/1.1 200\n\n<?xml version="1.0"?><rss><channel><link>https://example.com/</link><item/></channel></rss>',
    { content_type: "application/rss+xml", body_encoding: "utf8" });
  assert.equal(shown, `HTTP/1.1 200\n\n${[
    '<?xml version="1.0"?>',
    "<rss>",
    "  <channel>",
    "    <link>",
    "      https://example.com/",
    "    </link>",
    "    <item/>",
    "  </channel>",
    "</rss>",
  ].join("\n")}`);
});

test("the editable request keeps an HTML body as captured", () => {
  const request = "POST /upload HTTP/1.1\ncontent-type: text/html\n\n<p>a</p>";
  assert.equal(c.prettyFormat(request, {}, { jsonLines: false }), request);
});

// An end tag written "</li >" below is one HTML lets a page leave out. The
// page without them has the layout of the page with them.
for (const [name, page] of [
  ["list items and paragraphs", "<ul><li>One<ul><li>Inner</li ><li>Two</li ></ul></li ><li><p>Text</p ><p>More <b>bold</b></p ></li ></ul>"
    + "<p>After</p ><form><p>Field</p ></form><div>End</div>"],
  ["table parts, with a table in a cell", "<table><caption>Hosts</caption ><colgroup><col><col></colgroup ><thead><tr><th>Name</th ><th>Port</th ></tr ></thead >"
    + "<tbody><tr><td>a<table><tr><td>1</td ><td>2</td ></tr ></table></td ><td><p>b</p ></td ></tr ><tr><td>c</td ></tr ></tbody >"
    + "<tfoot><tr><td>d</td ></tr ></tfoot ></table><p>End</p >"],
  ["definition lists, options and ruby", "<dl><dt>Term</dt ><dd>Text<p>More</p ></dd ><dt>Next</dt ><dd>Last</dd ></dl>"
    + "<select><option>Any</option ><optgroup label=a><option>1</option ><option>2</option ></optgroup ><optgroup label=b><option>3</option ></optgroup ></select>"
    + "<ruby>A<rp>(</rp ><rt>a</rt ><rp>)</rp ></ruby>"],
  ["head and body", "<!DOCTYPE html><html><head><meta charset=utf-8><title>Guide</title><script>a()</script></head ><body><template><tr><td>1</td ></tr ></template><h1>Guide</h1><p>Text</p ></body ></html >"],
]) test(`${name} without their optional end tags have the layout of the full page`, () => {
  const full = html(page).split("\n");
  assert.equal(html(page.replace(/<\/\w+ >/g, "")), full.filter((line) => !/<\/\w+ >$/.test(line)).join("\n"));
});

test("an end tag closes neither a cell around it nor a block an inline element runs into", () => {
  const body = (page) => html(page).slice(HEAD.length + 2).split("\n");
  assert.deepEqual(body("<div><table><tr><td></div>a</td></tr></table></div>"),
    ["<div>", "  <table>", "    <tr>", "      <td>", "        </div>", "        a", "      </td>", "    </tr>", "  </table>", "</div>"]);
  assert.deepEqual(body('<div><a href="/x"><div>One</a></div><p>Two</p></div>'),
    ["<div>", '  <a href="/x">', "    <div>", "      One", "    </a>", "  </div>", "  <p>", "    Two", "  </p>", "</div>"]);
});

// The indent of each unclosed tag was added to every later line: a table of
// 58 KB became 264 MB.
test("no page grows by more than a small factor, or takes long", () => {
  const started = Date.now();
  for (const page of [
    `<ul>${"<li>item".repeat(5000)}</ul>`,
    `<table>${`<tr>${"<td>x".repeat(5)}`.repeat(2000)}</table>`,
    "<font>x".repeat(5000), "<b>".repeat(200000), "<b>x".repeat(200000),
    // Each of these end tags and blocks looks for what it closes in vain.
    `<p><button>${"<b>".repeat(100000)}${"</i><div></div>".repeat(100000)}`,
  ]) {
    const { length } = html(page);
    assert.ok(length < 12 * page.length + 1e5, `${page.slice(0, 20)}: ${page.length} grew to ${length}`);
  }
  assert.ok(Date.now() - started < 20000, `took ${Date.now() - started} ms`);
});
