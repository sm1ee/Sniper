// What changed between two responses of a Replay tab, on the one in view. The
// server compares them (src/response_changes.rs) and says where each change
// stands in the body. This finds the place in the text on screen.
(function (root) {
  "use strict";
  const LONGEST_GONE = 80;
  const LONGEST_TITLE = 500;

  const cut = (text, longest) => (text.length > longest ? `${text.slice(0, longest)}…` : text);

  // The response of an earlier send, up to the one in view.
  function earlierResponse(tab, against) {
    const sends = (tab?.historyEntries || []).slice(0, Math.max(0, tab?.historyIndex ?? 0));
    const answered = sends.map((send) => send.responseRecord).filter((record) => record?.response);
    return (against === "first" ? answered[0] : answered.at(-1)) || null;
  }

  function countLabel({ real, stopped }) {
    if (!real) return stopped ? "Not all compared" : "No changes";
    return `${real.toLocaleString()}${stopped ? "+" : ""} ${real === 1 && !stopped ? "change" : "changes"}`;
  }

  // Where offsets of the body as it came fall in the body as it is shown.
  // Pretty moves only the space between the tokens, so the rest is the same in
  // both. A point has two places: where what ends there ends, and where what
  // begins there begins. Null when the texts are not one.
  function shownOffsets(raw, shown, points) {
    const space = (text, at) => at < text.length && /\s/.test(text[at]);
    const places = new Map();
    let from = 0, to = 0;
    for (const point of [...new Set(points)].sort((a, b) => a - b)) {
      while (from < point && from < raw.length) {
        if (raw[from] === shown[to]) { from += 1; to += 1; }
        else if (space(shown, to)) to += 1;
        else if (space(raw, from)) from += 1;
        else return null;
      }
      const end = to;
      if (from < raw.length && !space(raw, from)) while (space(shown, to)) to += 1;
      places.set(point, { end, begin: to });
    }
    return places;
  }

  // The changes on the text in view: `ranges` colour what is there, `notes`
  // tell what has no place there. `body` is the body as it was compared.
  function placeChanges(changes, text, body) {
    const ranges = [], notes = [];
    const blank = text.indexOf("\n\n");
    const head = blank === -1 ? text : text.slice(0, blank);
    const bodyAt = blank === -1 ? text.length : blank + 2;
    const linesFrom = (at, part) => part.split("\n").map((line) => {
      const place = { line, at };
      at += line.length + 1;
      return place;
    });
    const lines = linesFrom(0, head).slice(1);
    // The trailers are the last lines, behind the blank one that ends the body.
    const tailAt = text.lastIndexOf("\n\n") + 2;
    const tail = linesFrom(tailAt, text.slice(tailAt));
    const mark = (from, to, change) => {
      if (from >= to) return;
      const was = change.old === undefined ? "New" : `Was ${cut(change.old, LONGEST_TITLE)}`;
      // Line by line, without the indent that Pretty gives a value.
      for (const line of text.slice(from, to).matchAll(/\S.*/g)) {
        const start = from + line.index;
        ranges.push({ from: start, to: start + line[0].length, noise: change.noise, title: was });
      }
    };
    const note = (from, text, change, line) => notes.push({
      at: from, text: cut(text, LONGEST_GONE), title: cut(text, LONGEST_TITLE), gone: change.new === undefined, line,
    });
    const points = changes.flatMap(({ range }) => (range ? [range.start, range.end] : []));
    const places = shownOffsets(body, text.slice(bodyAt), points);
    for (const change of changes) {
      if (change.part === "status") {
        const status = /^\S+ (\d+)/.exec(head);
        if (change.new !== undefined && status) mark(status[0].length - status[1].length, status[0].length, change);
      } else if (change.part === "header" || change.part === "trailer") {
        const [among, end] = change.part === "header" ? [lines, head.length] : [tail, text.length];
        if (change.new === undefined) {
          note(end, `${change.at}: ${change.old}`, change, true);
          continue;
        }
        const found = among.findIndex(({ line }) => line === `${change.at}: ${change.new}`);
        if (found === -1) continue;
        // Each header has a line of its own, also one that is there twice.
        const [{ line, at: start }] = among.splice(found, 1);
        mark(start + change.at.length + 2, start + line.length, change);
      } else if (!change.range) {
        note(head.length, `${change.old} → ${change.new}`, change, true);
      } else if (places) {
        const from = places.get(change.range.start), to = places.get(change.range.end);
        if (change.new !== undefined) mark(bodyAt + from.begin, bodyAt + to.end, change);
        else {
          const named = /^(line \d+)?$/.test(change.at) ? "" : `${change.at}: `;
          note(bodyAt + from.end, named + change.old, change, blank === -1);
        }
      }
    }
    return { ranges, notes };
  }

  // A field of CodeMirror's that keeps the changes until the text is another.
  function changesField(CM) {
    class Note extends CM.WidgetType {
      constructor(note) { super(); this.note = note; }
      eq(other) { return other.note.text === this.note.text && other.note.title === this.note.title; }
      toDOM() {
        const { text, title, gone, line } = this.note;
        const element = document.createElement(gone ? "del" : "span");
        element.className = `tok-change-note${line ? " is-line" : ""}`;
        element.textContent = text;
        element.title = gone ? `Gone: ${title}` : title;
        return element;
      }
    }
    const set = CM.StateEffect.define();
    const field = CM.StateField.define({
      create: () => CM.Decoration.none,
      update(value, transaction) {
        const placed = transaction.effects.find((effect) => effect.is(set))?.value;
        if (!placed) return transaction.docChanged ? CM.Decoration.none : value;
        const length = transaction.state.doc.length;
        return CM.Decoration.set([
          ...placed.ranges.filter(({ to }) => to <= length).map(({ from, to, noise, title }) => CM.Decoration.mark({
            class: noise ? "tok-change-noise" : "tok-change", attributes: { title },
          }).range(from, to)),
          ...placed.notes.filter(({ at }) => at <= length)
            .map((note) => CM.Decoration.widget({ widget: new Note(note), side: 1 }).range(note.at)),
        ], true);
      },
      provide: (field) => CM.EditorView.decorations.from(field),
    });
    return { field, set };
  }

  function createController(host) {
    const { box, button, menuButton } = host;
    let on = false, against = "previous";
    // The two responses that were asked for last, and what came back.
    let asked = "", comparison = null;
    // The first change comes into view once, and not at each redraw.
    let reveal = false;

    function pair() {
      const tab = host.tab();
      if (!tab || tab.type === "websocket") return {};
      return { sends: tab.historyEntries?.length || 0, after: tab.responseRecord, before: earlierResponse(tab, against),
        other: earlierResponse(tab, against === "first" ? "previous" : "first") };
    }

    function sync() {
      const { sends, after, before, other } = pair();
      const ready = Boolean(after?.response && before);
      const key = on && ready ? `${before.id} ${after.id}` : "";
      if (key !== asked) {
        asked = key;
        comparison = null;
        reveal = true;
        if (key) ask(key, before, after);
      }
      box.hidden = !(sends > 1);
      button.disabled = !ready;
      button.setAttribute("aria-pressed", String(on));
      button.textContent = comparison ? countLabel(comparison) : "Changes";
      const since = against === "first" ? "the first response" : "the response before it";
      button.title = [
        `What changed since ${since}`,
        comparison?.noise ? `${comparison.noise.toLocaleString()} more changed by ${comparison.noise === 1 ? "itself" : "themselves"}: a time, an id, a random value` : "",
        comparison?.note?.replace(/\.$/, ""),
      ].filter(Boolean).join(". ");
      menuButton.hidden = !on || !ready || before === other;
      const placed = comparison && host.text() !== null
        ? placeChanges(comparison.changes, host.text(), host.body(after.response)) : { ranges: [], notes: [] };
      const first = placed.ranges.find((range) => !range.noise)?.from ?? placed.notes[0]?.at;
      host.paint(placed, reveal && comparison ? first : undefined);
      if (comparison) reveal = false;
    }

    function ask(key, before, after) {
      host.compare(before, after).then((answer) => {
        if (asked !== key) return;
        comparison = answer;
        sync();
      }).catch((error) => {
        if (asked !== key) return;
        on = false;
        sync();
        host.fail(error);
      });
    }

    button.addEventListener("click", () => {
      on = !on;
      if (on) host.showText();
      sync();
    });
    menuButton.addEventListener("click", (event) => {
      // The document closes a menu on a click that reaches it.
      event.stopPropagation();
      const row = (label, value) => ({
        label,
        on: against === value,
        pick() {
          against = value;
          sync();
        },
      });
      host.menu(menuButton, [{ rows: [row("Compare with the response before it", "previous"), row("Compare with the first response", "first")] }]);
    });
    return { sync };
  }

  let controller = null;
  const api = {
    earlierResponse, countLabel, shownOffsets, placeChanges, changesField, createController,
    init(host) { controller = createController(host); controller.sync(); },
    sync() { controller?.sync(); },
  };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperReplayChanges = api;
})(typeof globalThis !== "undefined" ? globalThis : window);
