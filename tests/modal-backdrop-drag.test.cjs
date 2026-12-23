// A drag that selects text in a dialog can end on its backdrop. The browser then
// clicks the backdrop, and Detection rules threw the unsaved rules away.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

function page() {
  const capture = { mousedown: [], click: [] };
  const element = (...classes) => ({ classList: { contains: name => classes.includes(name) } });
  loadFunctions(["ignoreDragsOntoBackdrops"], {
    document: { addEventListener: (type, listener, phase) => { assert.equal(phase, true); capture[type].push(listener); } },
  }).ignoreDragsOntoBackdrops();
  // Whether the click reaches the dialog's own listener.
  const clicks = (pressed, target) => {
    let reaches = true;
    const send = (type, event) => capture[type].forEach(listener => listener(event));
    if (pressed) send("mousedown", { target: pressed });
    send("click", { target, stopPropagation() { reaches = false; } });
    return reaches;
  };
  return { clicks, backdrop: element("modal-backdrop"), field: element("field"), button: element("modal-close") };
}

test("a drag out of a dialog does not click its backdrop", () => {
  const { clicks, backdrop, field } = page();
  assert.equal(clicks(field, backdrop), false);
  assert.equal(clicks(backdrop, backdrop), true, "a click on the backdrop closes it as before");
});

test("clicks anywhere else pass, also those without a press such as Enter on a button", () => {
  const { clicks, backdrop, field, button } = page();
  assert.equal(clicks(field, field), true);
  assert.equal(clicks(field, button), true);
  assert.equal(clicks(null, button), true);
  assert.equal(clicks(backdrop, backdrop), true);
});

test("every dialog that closes on its backdrop is covered", () => {
  assert.match(appSource, /^  ignoreDragsOntoBackdrops\(\);$/m);
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  for (const id of ["displaySettingsModal", "filterModal", "compareModal", "curlImportModal", "scannerSettingsBackdrop", "serviceMapApiDocs"]) {
    assert.match(html, new RegExp(`class="modal-backdrop hidden" id="${id}"`), id);
  }
  assert.match(appSource, /backdrop\.className = "modal-backdrop confirm-dialog-backdrop"/);
});
