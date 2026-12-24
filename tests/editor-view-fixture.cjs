// The editor of app.js on the shipped CodeMirror, over a page just large enough
// to draw in: an element has children, and a size of 800 by 600 while it is on
// screen. Every line is as high as CodeMirror takes it for before it measures.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

function section(from, to) {
  const start = appSource.indexOf(from), end = appSource.indexOf(to, start);
  assert.ok(start > 0 && end > start, `missing section: ${from}`);
  return appSource.slice(start, end);
}

function page() {
  const shown = { value: true };
  class Node {
    constructor(type, name) {
      this.nodeType = type; this.nodeName = name; this.childNodes = []; this.parentNode = null;
      this.attributes = []; this.style = { setProperty() {} }; this.className = ""; this.classList = { add() {}, remove() {}, toggle() {} }; this.scrollTop = this.scrollLeft = 0;
    }
    get ownerDocument() { return document; }
    get firstChild() { return this.childNodes[0] || null; }
    get lastChild() { return this.childNodes.at(-1) || null; }
    get nextSibling() { return this.parentNode?.childNodes[this.parentNode.childNodes.indexOf(this) + 1] || null; }
    get isConnected() { return this === document || Boolean(this.parentNode?.isConnected); }
    get textContent() { return this.nodeType === 3 ? this.nodeValue : this.childNodes.map((node) => node.textContent).join(""); }
    set textContent(value) { this.childNodes = []; if (value) this.appendChild(document.createTextNode(value)); }
    insertBefore(node, before) {
      node.remove();
      this.childNodes.splice(before ? this.childNodes.indexOf(before) : this.childNodes.length, 0, node);
      node.parentNode = this;
      return node;
    }
    appendChild(node) { return this.insertBefore(node, null); }
    replaceChild(node, old) { this.insertBefore(node, old); old.remove(); return old; }
    removeChild(node) { node.remove(); return node; }
    remove() {
      const at = this.parentNode ? this.parentNode.childNodes.indexOf(this) : -1;
      if (at >= 0) this.parentNode.childNodes.splice(at, 1);
      this.parentNode = null;
    }
    contains(node) { return node === this || this.childNodes.some((child) => child.contains(node)); }
    getAttribute(name) { return this.attributes.find((attribute) => attribute.name === name)?.value ?? null; }
    setAttribute(name, value) { this.removeAttribute(name); this.attributes.push({ name, value: String(value) }); }
    removeAttribute(name) { this.attributes = this.attributes.filter((attribute) => attribute.name !== name); }
    addEventListener() {}
    removeEventListener() {}
    isA(name) { return ` ${this.className} ${this.getAttribute("class") || ""} `.includes(` ${name} `); }
    get clientHeight() { return !shown.value ? 0 : this.isA("cm-line") ? 14 : this.isA("cm-content") ? 1e8 : 600; }
    get clientWidth() { return shown.value ? 800 : 0; }
    get offsetWidth() { return this.clientWidth; }
    get offsetHeight() { return this.clientHeight; }
    get scrollHeight() { return this.isA("cm-scroller") && shown.value ? 1e8 : this.clientHeight; }
    get scrollWidth() { return this.clientWidth; }
    getBoundingClientRect() {
      const top = this.isA("cm-content") ? -this.parentNode.scrollTop : 0, height = this.clientHeight;
      return { left: 0, right: this.clientWidth, width: this.clientWidth, top, bottom: top + height, height };
    }
    getClientRects() { return shown.value ? [this.getBoundingClientRect()] : []; }
  }
  const document = new Node(9, "#document");
  const frames = [];
  const window = {
    document, navigator: { userAgent: "node", platform: "MacIntel", vendor: "" }, innerWidth: 1000, innerHeight: 800,
    addEventListener() {}, removeEventListener() {}, setTimeout: () => 0, clearTimeout() {},
    requestAnimationFrame: (run) => frames.push(run), cancelAnimationFrame() {},
    getComputedStyle: () => ({ whiteSpace: "break-spaces", direction: "ltr", paddingTop: "0", paddingBottom: "0", overflowY: "auto" }),
    Window: class {},
    MutationObserver: class { observe() {} disconnect() {} takeRecords() { return []; } },
  };
  Object.assign(document, {
    defaultView: window, documentElement: { style: {} }, getSelection: () => null, hasFocus: () => false,
    createElement: (name) => new Node(1, name.toUpperCase()),
    createTextNode: (value) => Object.assign(new Node(3, "#text"), { nodeValue: value }),
    createRange: () => ({ setStart() {}, setEnd() {}, getClientRects: () => [], getBoundingClientRect: () => ({ left: 0, right: 0, top: 0, bottom: 0 }) }),
  });
  document.head = document.appendChild(document.createElement("head"));
  document.body = document.appendChild(document.createElement("body"));
  return { window, document, frames, shown };
}

/** A `SniperCodeView` that can be shown, hidden and scrolled, and what it drew. */
function openEditor(options = {}, globals = {}) {
  const { window, document, frames, shown } = page();
  const bundle = vm.createContext({ console: { ...console, warn() {} }, ...window, window });
  vm.runInContext(`${fs.readFileSync(path.join(__dirname, "../web/codemirror.bundle.js"), "utf8")}\nthis.CM = CM;`, bundle);
  const context = loadFunctions(["escapeHtml", "highlightJavaScriptLine", "highlightJsonLine", "highlightBodyLine", "looksLikeJson",
    "looksLikeMarkup", "looksLikeFormEncoded", "highlightStartLine", "statusTone", "highlightRequestTarget", "highlightQueryString",
    "highlightHeaderLine", "highlightHeaderValue", "highlightCookieValue", "inferBodyHighlightMode", "highlightMarkupLine",
    "highlightMarkupToken", "highlightMarkupAttributes", "highlightMarkupPunctuation", "highlightCssLine", "highlightCssValue",
    "forEachCodeSearchMatch"], { CM: bundle.CM, SniperFuzzerWorkflow: { BYTE_A7: "\ue0a7", BYTE_24: "\ue024" }, window, document, ...globals });
  vm.runInContext(`${section("const sniperCMTheme =", "// CodeMirror-based code pane instances")}
    Object.assign(this, { SniperCodeView, searchDecoField, changedDecoField, packetEvidenceField });`, context);
  const editor = new context.SniperCodeView(document.body, { httpHighlight: true, ...options });
  const { view } = editor;
  /** Lets the page's next frames run, as the browser would. */
  const settle = () => { while (frames.length) { frames.splice(0); view.measure(); } };
  settle();
  return {
    context, editor, view, settle,
    show(value) { shown.value = value; view.requestMeasure(); settle(); },
    scrollTo(top) {
      // Lines stand still here while CodeMirror measures them, so its first try
      // drifts. The second starts from lines that it knows.
      for (let tries = 0; tries < 2; tries += 1) { view.scrollDOM.scrollTop = top; view.requestMeasure(); settle(); }
    },
    drawnLines: () => view.contentDOM.childNodes.length,
  };
}

module.exports = { openEditor };
