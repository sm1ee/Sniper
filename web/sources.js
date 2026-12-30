// The original source in a captured source map: Sources, beside Pretty and Raw
// in HTTP and in Replay. The server reads the map (src/source_maps.rs). Here is
// the list of its files; the one that is chosen stands in the pane's own editor,
// so that search and copy work on it as they do on a response.
(function (root) {
  "use strict";
  // A few files are found without looking for them.
  const FILTERED_FROM = 12;
  // `-10.stories.tsx`, or the hash of a chunk: all the extensions of a name, and
  // some signs before them.
  const END = /[^.]{0,6}(?:\.[^.]*)*$/;
  const LONGEST_END = 16;

  const known = new WeakMap();
  let lists = 0;

  function hasTexts(text) {
    // The JSON of a map, which can have `)]}'` before it.
    if (/^\s*(?:\)\]\}[^{]{0,20})?\{/.test(text.slice(0, 200))) {
      const texts = /"sourcesContent"\s*:\s*\[(?:\s*null\s*,)*\s*"/y;
      // Webpack writes it at the end of a map of 60 MB.
      for (let at = text.indexOf('"sourcesContent"'); at !== -1; at = text.indexOf('"sourcesContent"', at + 1)) {
        texts.lastIndex = at;
        if (texts.test(text)) return true;
      }
      return false;
    }
    // What `comment` in src/source_maps.rs takes for the comment, and no other:
    // the server reads the map that this one names.
    const comment = "sourceMappingURL=";
    for (let at = text.length, places = 20; at > 0 && places; places -= 1) {
      at = text.lastIndexOf(comment, at - 1);
      if (at === -1) break;
      const end = text.indexOf("\n", at);
      const name = text.slice(at + comment.length, end === -1 ? text.length : end).trim();
      const before = text.slice(Math.max(0, at - 20), at);
      if (name && !/[ \t"'`]/.test(name) && /\/\/[#@][ \t]*$/.test(before)) return name.startsWith("data:");
    }
    return false;
  }

  // Whether a response is a source map with sources, or a script with one inside.
  function hasSources(response, path = "") {
    if (!response?.body_preview) return false;
    // One that was too long to be inflated is for the server to look into.
    if (response.body_encoding === "base64") return /\.map$/.test(path.split(/[?#]/)[0]);
    if (!known.has(response)) known.set(response, hasTexts(response.body_preview));
    return known.get(response);
  }

  // `load(id, name)` asks the server for the files, or for one with its text.
  // `changed()` draws the pane again. `inTab(id)` says whether a tab still has a
  // response, which then opens at the file that was chosen last.
  function createController({ shell, load, changed, inTab = () => false }) {
    const make = (tag, className, attributes = {}) => {
      const element = Object.assign(document.createElement(tag), { className });
      for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
      return element;
    };
    const panel = make("div", "source-files");
    const head = make("div", "source-files-head");
    const filterBox = make("label", "pane-search");
    const filter = make("input", "", { type: "search", placeholder: "Filter files", "aria-label": "Filter files" });
    const librariesBox = make("label", "source-libraries");
    const libraries = make("input", "switch-input", { type: "checkbox", role: "switch" });
    const partial = make("p", "render-banner");
    const list = make("div", "source-list", { role: "listbox", tabindex: "0", "aria-label": "Files" });
    const rows = make("div", "source-rows", { role: "presentation" });
    filterBox.append(filter);
    librariesBox.append("Libraries", libraries);
    partial.textContent = "Part of the body is missing, so this may be incomplete.";
    list.append(rows);
    head.append(filterBox, librariesBox);
    panel.append(head, partial, list);

    const part = `sourceFile${lists += 1}-`;
    let id = "", tab, files = [], found = [], chosen = null, reading = false;
    // The name of the file that was chosen last, by response.
    const last = new Map();
    // What the editor has: the text of a file, or why there is none.
    let shown = { text: "", name: "" };
    let rowHeight = 24;

    // The end of a name tells files apart too, so what does not fit goes out of
    // the middle: the start gives way (styles.css), and the end stays.
    function fileName(text) {
      const name = make("span", "source-name");
      // Half a sign stays with its other half.
      const end = END.exec(text)[0].slice(-LONGEST_END).replace(/^[\uDC00-\uDFFF]/, "");
      const parts = [text.slice(0, text.length - end.length), end].filter(Boolean);
      // A space at the cut would not be drawn.
      name.append(...parts.map((part) => Object.assign(make("span", ""), { textContent: part.replace(/\s/g, "\u00a0") })));
      return name;
    }

    function row(file, at) {
      const slash = file.name.lastIndexOf("/");
      const element = make("div", "source-file", {
        role: "option", id: part + at, "aria-selected": String(file === chosen), "aria-setsize": found.length, "aria-posinset": at + 1, "aria-label": file.name, title: file.source,
      });
      const name = fileName(file.name.slice(slash + 1)), folder = make("span", "source-folder");
      folder.textContent = file.name.slice(0, Math.max(0, slash));
      element.append(name, folder);
      element.dataset.at = at;
      element.style.top = `${at * rowHeight}px`;
      return element;
    }

    // Only the rows in view are there: a map can have 5,000 files and more.
    function draw() {
      const first = Math.max(0, Math.floor(list.scrollTop / rowHeight) - 10);
      const last = first + Math.ceil((list.clientHeight || 600) / rowHeight) + 20;
      rows.style.height = `${found.length * rowHeight}px`;
      rows.replaceChildren(...found.slice(first, last).map((file, at) => row(file, first + at)));
      if (!found.length && files.length) {
        const none = make("p", "source-none", { role: "status" });
        none.textContent = "No matches";
        rows.append(none);
      }
      const at = found.indexOf(chosen);
      if (at < first || at >= last) list.removeAttribute("aria-activedescendant");
      else list.setAttribute("aria-activedescendant", part + at);
      const real = found.length ? rows.firstElementChild?.offsetHeight : 0;
      if (real && real !== rowHeight) { rowHeight = real; draw(); }
    }

    function reveal() {
      const top = found.indexOf(chosen) * rowHeight;
      if (top < 0) return;
      if (top < list.scrollTop) list.scrollTop = top;
      else if (top + rowHeight > list.scrollTop + list.clientHeight) list.scrollTop = top + rowHeight - list.clientHeight;
    }

    function find() {
      const text = filter.value.trim().toLowerCase();
      const own = files.some((file) => !file.library), other = files.some((file) => file.library);
      librariesBox.hidden = !own || !other;
      filterBox.hidden = files.length <= FILTERED_FROM;
      head.hidden = librariesBox.hidden && filterBox.hidden;
      found = files.filter((file) => (!file.library || !own || libraries.checked) && file.name.toLowerCase().includes(text));
    }

    function choose(file) {
      // One that could not be read is asked for again.
      if (!file || file === chosen && (reading || shown.name)) return;
      chosen = file;
      last.set(id, file.name);
      reveal();
      draw();
      if (!reading) read();
    }

    // The pane has another view while the list is out of sight.
    const redraw = () => { if (panel.parentElement === shell) changed(); };

    // One at a time: a key that is held down goes past files that nobody reads.
    async function read() {
      const file = chosen;
      let now;
      reading = true;
      // Another file's text must not stand beside this name for long. Without a
      // choice, the pane has what another row says by now.
      const late = setTimeout(() => {
        if (!chosen) return;
        shown = { text: "Loading the file…", name: "" };
        redraw();
      }, 400);
      try {
        now = { text: (await load(id, file.name)).files[0].text, name: file.name };
      } catch (error) {
        now = { text: error.message, name: "" };
      }
      clearTimeout(late);
      reading = false;
      if (chosen !== file) {
        if (chosen) read();
        return;
      }
      shown = now;
      redraw();
    }

    async function open(of) {
      for (const it of last.keys()) if (!inTab(it)) last.delete(it);
      id = of;
      files = [];
      chosen = null;
      filter.value = "";
      partial.hidden = true;
      shown = { text: "Loading the files…", name: "" };
      find();
      let map;
      try {
        map = await load(of);
      } catch (error) {
        map = { files, says: error.message };
      }
      if (id !== of) return;
      ({ files } = map);
      partial.hidden = !map.partial;
      find();
      list.scrollTop = 0;
      draw();
      if (files.length) return choose(found.find((file) => file.name === last.get(of)) ?? found[0]);
      shown = { text: map.says || "The source map has no source in it.", name: "" };
      redraw();
    }

    filter.addEventListener("input", () => { find(); list.scrollTop = 0; draw(); });
    libraries.addEventListener("change", () => { find(); draw(); reveal(); });
    list.addEventListener("scroll", draw);
    rows.addEventListener("click", ({ target }) => choose(found[target.closest(".source-file")?.dataset.at]));
    panel.addEventListener("keydown", (event) => {
      if (event.isComposing || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
      const page = Math.max(1, Math.floor(list.clientHeight / rowHeight) - 1), at = found.indexOf(chosen);
      const inList = event.target === list;
      const to = {
        ArrowDown: at + 1, ArrowUp: at - 1, PageDown: at + page, PageUp: at - page,
        Home: inList ? 0 : undefined, End: inList ? found.length - 1 : undefined,
      }[event.key];
      if (to === undefined) return;
      event.preventDefault();
      choose(found[Math.max(0, Math.min(found.length - 1, to))]);
    });
    if (root.ResizeObserver) new root.ResizeObserver(() => { if (list.clientHeight) draw(); }).observe(list);

    return {
      // What the editor shows for this record; the list comes beside it. Another
      // tab can have the same one, and what was typed in the filter is not of it.
      show(record, of) {
        if (record.id !== id || of !== tab) {
          tab = of;
          open(record.id);
        }
        if (panel.parentElement !== shell) {
          shell.classList.add("has-source-files");
          shell.prepend(panel);
          draw();
          reveal();
        }
        return shown;
      },
      hide() {
        if (panel.parentElement !== shell) return;
        shell.classList.remove("has-source-files");
        panel.remove();
      },
      // The name of the file in the editor, if there is one.
      file: () => (panel.parentElement === shell && shown.name ? shown : null),
    };
  }

  const api = { hasSources, createController };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperSources = api;
})(typeof window === "undefined" ? globalThis : window);
