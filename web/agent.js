(function (root) {
  "use strict";
  const MODES = [["look", "Look only"], ["ask", "Ask before sending"], ["scope", "Send in Scope"], ["any", "Ask when risky"], ["never", "Never ask"]];
  const EFFORTS = { xhigh: "Extra high" };
  // Offered after a turn that sent something.
  const NEXT = ["Write up as finding", "Check other endpoints"];
  // Offered in an empty conversation, by what is on screen: a glyph, and the
  // words a press writes. "…" is where the person has to go on.
  const READ = "M5 7h14M5 12h14M5 17h8";
  const SHIELD = "M12 4l7 2.5v5c0 4.3-2.9 7.2-7 8.5-4.1-1.3-7-4.2-7-8.5v-5zM12 8.5v4M12 15.5v.01";
  const PLANE = "M20 4l-9.5 9.5M20 4l-6 16-3.5-6.5L4 10z";
  const BRACES = "M9 5c-4 0-1 6-4.5 7C8 13 5 19 9 19M15 5c4 0 1 6 4.5 7C16 13 19 19 15 19";
  const STARTS = {
    nothing: [
      ["M12 20a8 8 0 1 0 0-16 8 8 0 0 0 0 16zM4 12h16M12 4c5 5 5 11 0 16-5-5-5-11 0-16z", "Open a browser"],
      ["M12 18a6 6 0 1 0 0-12 6 6 0 0 0 0 12zM12 3v5M12 16v5M3 12h5M16 12h5", "Set the Scope to…"],
      [PLANE, "Send a request to…"],
      ["M6 4v12a2 2 0 0 0 2 2h4M6 10h6M15 10h4M15 18h4", "Find the endpoints of…"],
    ],
    traffic: [
      [READ, "Explain what this site does"],
      [SHIELD, "Look for weak points"],
      [PLANE, "Check what works without sign-in"],
      [BRACES, "Try payloads in a parameter"],
      ["M4 5h6v5H4zM14 14h6v5h-6zM7 10v4.5a2 2 0 0 0 2 2h5", "Make a sequence of the sign-in"],
    ],
    request: [
      [READ, "Explain this request"],
      [SHIELD, "Look for weak points in it"],
      [PLANE, "Send it without the sign-in"],
      [BRACES, "Try payloads in its parameters"],
      ["M9 6v12M15 6v12", "Intercept requests like this"],
    ],
  };
  const PAGE = "M14 4H7v16h11V8zM14 4v4h4";
  // What a table shows of a file: one can have a million cells.
  const TABLE = { rows: 500, columns: 100 };
  // Characters of a file that are read for their Markdown or their colours. The
  // nodes of a longer one hold the window for seconds.
  const READ_FOR_LOOKS = 256 * 1024;
  const plain = (line) => line.replace("…", "");
  const BUTTONS = [...NEXT, ...Object.values(STARTS).flat().map(([, line]) => plain(line))];
  // Characters of a request in its card; the Replay tab has the rest.
  const CARD_TEXT = 6000;
  // Every program takes a picture of this size, and this many of them: files
  // count as well. The server refuses what is much larger
  // (src/agent/pictures.rs). One of more pixels than the last is not read at all.
  const PICTURES = { most: 5, side: 1568, bytes: 500 * 1024, pixels: 50e6 };
  // What it is by its first bytes, as the server tells it.
  const PICTURE_KINDS = [[/^\x89PNG/, "image/png"], [/^\xff\xd8\xff/, "image/jpeg"], [/^GIF8/, "image/gif"], [/^RIFF[^]{4}WEBP/, "image/webp"]];
  // Of a text file, as UTF-8. The server refuses a larger one (src/agent/files.rs).
  const TEXT_BYTES = 2 * 1024 * 1024;
  async function pictureKind(file) {
    const head = String.fromCharCode(...new Uint8Array(await file.slice(0, 12).arrayBuffer()));
    return PICTURE_KINDS.find(([starts]) => starts.test(head))?.[1];
  }
  const ONLY_PICTURES = "Only PNG, JPEG, GIF and WebP images can be sent.";
  // How one that is too large is drawn again, the best first.
  const DRAWN_AS = [["image/png"], ...[0.8, 0.7, 0.55, 0.4].map((quality) => ["image/jpeg", quality])];
  // What a drawing may be made of. Each part is shown once, so it costs what its
  // text does: a few lines of <use> in <use> take gigabytes to show. The agent
  // is told these (INSTRUCTIONS in src/agent/run.rs).
  const DRAWING = {
    characters: 30000, parts: 1000, deep: 16,
    elements: new Set(("svg g defs title desc path rect circle ellipse line polyline polygon text tspan "
      + "linearGradient radialGradient stop marker").split(" ")),
    attributes: new Set(("xmlns xmlns:xlink version id class role aria-label viewBox preserveAspectRatio width height "
      + "x y x1 y1 x2 y2 dx dy cx cy r rx ry fx fy d points transform opacity color fill fill-opacity fill-rule "
      + "stroke stroke-width stroke-opacity stroke-linecap stroke-linejoin stroke-miterlimit "
      + "font-family font-size font-weight font-style letter-spacing text-anchor dominant-baseline alignment-baseline "
      + "offset stop-color stop-opacity gradientUnits gradientTransform "
      + "marker-start marker-end markerWidth markerHeight markerUnits refX refY orient").split(" ")),
  };
  // An Enter sooner than this after a card came was meant for something else.
  const CARD_SEEN_MS = 500;
  // How long the keys rest before a card asks as whom an edited request goes.
  const NAME_REST_MS = 250;

  const duration = (seconds) => {
    if (seconds < 1) return "<1s";
    const hours = Math.floor(seconds / 3600), minutes = Math.floor(seconds / 60) % 60;
    if (hours) return `${hours}h ${minutes}m`;
    return minutes ? `${minutes}m ${seconds % 60}s` : `${seconds}s`;
  };
  const effortLabel = (level) => EFFORTS[level] || level.charAt(0).toUpperCase() + level.slice(1);

  // The agent's words as nodes. They can repeat captured traffic, so nothing
  // in them becomes markup, and a link or a picture stays text: following one
  // would tell its host what was read here. A number of a request is the one
  // thing that leads somewhere: `number` makes its node, and `picture` that of
  // the picture its response is, which Sniper has already.
  function inline(text, make, { number, picture } = {}) {
    const parts = text.split(/(`[^`\n]+`|!\[[^[\]\n]*\]\(#\d{1,9}\)|\*\*(?:[^*]|\*(?!\*))+\*\*|#\d{1,9}(?!\w))/);
    return parts.map((part, at) => {
      if (!part) return null;
      if (/^`[^`]+`$/.test(part)) return make("code", "", part.slice(1, -1));
      if (/^\*\*[^]+\*\*$/.test(part)) return make("strong", "", inline(part.slice(2, -2), make, { number, picture }));
      const [, words, of] = picture && part.match(/^!\[([^]*)\]\(#(\d+)\)$/) || [];
      if (of) return picture(part, words, Number(of));
      if (number && /^#\d+$/.test(part) && /(?:^|[\s([,–-])$/.test(parts[at - 1])) return number(part);
      return make("span", "", part);
    }).filter(Boolean);
  }

  // Steps that stand together in one line. Only the words that Sniper itself
  // begins a step with tell what it was, and never what was captured.
  function whatWasDone(steps) {
    const of = (test) => {
      const found = steps.filter(test);
      return [found.length, new Set(found.map((step) => step.record_id)).size];
    };
    const [reads, read] = of(({ text, record_id: id }) => id && text.startsWith("Read ") && !text.startsWith("Read the finding "));
    const [searches] = of(({ text }) => text.startsWith("Searched "));
    const [sends, sent] = of(({ record_id: id, tab_id: tab }) => id && tab);
    const more = steps.length - reads - searches - sends;
    const count = (number, word) => `${number} ${word}${number === 1 ? "" : "s"}`;
    if (more === steps.length) return count(more, "step");
    const says = [
      read && "read " + count(read, "request"),
      searches && "searched " + count(searches, "time"),
      sent && "sent " + count(sent, "request"),
      more && count(more, "more step"),
    ].filter(Boolean).join(", ");
    return says[0].toUpperCase() + says.slice(1);
  }

  // `number`, `picture` and `code` make the nodes of a request's number, of the
  // picture it got, and of a block of code, where these do something. `code`
  // also gets the word after the fence, and whether the block is whole. A file
  // is a page of its own: a picture of another host, which is not loaded, is no
  // part of it.
  function prose(text, make, { number, picture, code = (text) => make("pre", "", text), isFile } = {}) {
    const words = (text) => inline(isFile
      ? text.replace(/`[^`\n]+`|!\[[^[\]\n]*\]\((?!#)[^()\n]*\)/g, (part) => (part[0] === "`" ? part : ""))
      : text, make, { number, picture });
    const lines = text.split("\n"), blocks = [];
    // A bar that belongs to a cell is written with a backslash.
    const cells = (line) => line.trim().replace(/\\\|/g, "\0").replace(/^\||\|$/g, "").split("|")
      .map((cell) => cell.trim().replace(/\0/g, "|"));
    // The line under the head of a table. Each letter is looked at once, or a
    // line that is made for it holds the window for minutes.
    const isRule = (line = "") => /^[\s:|-]+$/.test(line) && line.includes("-");
    // The lists the last item was in, the outermost first.
    let lists = [], paragraph = [];
    const endParagraph = () => {
      const parts = words(paragraph.join("\n"));
      if (parts.length) blocks.push(make("p", "", parts));
      paragraph = [];
    };
    for (let at = 0; at < lines.length; at += 1) {
      const line = lines[at];
      const item = line.match(/^(\s*)(?:[-*•]|(\d{1,4})[.)])\s+([^]*)$/);
      if (item) {
        endParagraph();
        const tag = item[2] ? "ol" : "ul", indent = item[1].length;
        while (lists.length > 1 && indent < lists[lists.length - 1].indent) lists.pop();
        let list = lists[lists.length - 1];
        // In a list of its own, inside the item above it: the numbers around it
        // do not count its items.
        const nested = !!list && indent > list.indent + 1;
        if (!list || nested || list.tag !== tag) {
          if (!nested) lists.pop();
          list = { tag, node: make(tag, "") };
          if (item[2]) list.node.setAttribute("start", item[2]);
          const outer = lists[lists.length - 1];
          if (outer) outer.item.append(list.node); else blocks.push(list.node);
          lists.push(list);
        }
        list.indent = indent;
        const fence = /^```[^`]*$/.test(item[3]);
        list.item = make("li", "", fence ? [] : words(item[3]));
        list.node.append(list.item);
        // A block of code that begins beside its number is read as one below it.
        if (fence) lines[at--] = " ".repeat(line.length - item[3].length) + item[3];
        continue;
      }
      // Blank lines are between the items of one list too.
      if (!line.trim()) { endParagraph(); continue; }
      lists = [];
      if (/^\s*```/.test(line)) {
        endParagraph();
        const block = [];
        // Without the indent of the item it is in, which is no part of the code.
        const inside = new RegExp(`^\\s{0,${line.search(/\S/)}}`);
        for (at += 1; at < lines.length && !/^\s*```/.test(lines[at]); at += 1) block.push(lines[at].replace(inside, ""));
        const whole = at < lines.length;
        // Not half of it, which can be the name of another language.
        const word = whole || block.length ? line.match(/```\s*(\S*)/)[1].toLowerCase() : "";
        // The half of the fence that ends it.
        if (!whole && /^\s*`{1,2}$/.test(block.at(-1))) block.pop();
        blocks.push(code(block.join("\n"), word, whole));
      } else if (/^\s*\|/.test(line) && isRule(lines[at + 1])) {
        endParagraph();
        const row = (tag, source) => make("tr", "", cells(source).map((cell) => make(tag, "", words(cell))));
        const rows = [row("th", line)];
        for (at += 2; at < lines.length && /^\s*\|/.test(lines[at]); at += 1) rows.push(row("td", lines[at]));
        at -= 1;
        blocks.push(make("div", "agent-table", [make("table", "", rows)]));
      } else if (/^\s*(?:-{3,}|\*{3,})\s*$/.test(line)) {
        endParagraph();
      } else if (/^#{1,6}\s/.test(line)) {
        endParagraph();
        blocks.push(make("p", "agent-heading", words(line.replace(/^#+\s+/, ""))));
      } else {
        paragraph.push(line);
      }
    }
    endParagraph();
    return blocks;
  }

  async function inBase64(blob) {
    let bytes = "";
    for (const byte of new Uint8Array(await blob.arrayBuffer())) bytes += String.fromCharCode(byte);
    return root.btoa(bytes);
  }
  const dataUrl = async (blob, type) => `data:${type};base64,${await inBase64(blob)}`;

  // A picture as it goes to the agent, in a data: URL: as it is where it is
  // small enough, and else drawn again, which leaves one frame of a moving one.
  // `open` gives its size and draws it, if it has not too many pixels.
  async function fitImage(file, open) {
    const type = await pictureKind(file);
    if (!type) throw new Error(ONLY_PICTURES);
    const image = await open(new Blob([file], { type }), PICTURES.pixels).catch(() => ({}));
    if (image.width * image.height > PICTURES.pixels) throw new Error("An image can have 50 million pixels at most.");
    const longest = Math.max(image.width, image.height);
    if (longest <= PICTURES.side && file.size <= PICTURES.bytes) return dataUrl(file, type);
    for (let by = Math.min(1, PICTURES.side / longest); longest * by >= 1; by *= 0.75) {
      const size = [image.width, image.height].map((side) => Math.max(1, Math.round(side * by)));
      for (const as of DRAWN_AS) {
        const drawn = await image.draw(...size, ...as);
        if (drawn?.size <= PICTURES.bytes) return dataUrl(drawn, drawn.type);
      }
    }
    throw new Error("This image cannot be read.");
  }

  // What goes beside a message: an image as above, or the text of a file. Its
  // bytes say which it is, and not its name.
  async function readFile(file, open) {
    const unreadable = () => { throw new Error("This file cannot be read."); };
    if (await pictureKind(file).catch(unreadable)) return { isImage: true, url: await fitImage(file, open) };
    // The beginning of a large one is enough to say why it is not taken.
    const isLarge = file.size > TEXT_BYTES;
    const bytes = new Uint8Array(await (isLarge ? file.slice(0, 65536) : file).arrayBuffer().catch(unreadable));
    // What Windows writes with two bytes for a letter says so at its beginning.
    const mark = bytes[0] * 256 + bytes[1], as = { 0xFFFE: "utf-16le", 0xFEFF: "utf-16be" }[mark] || "utf-8";
    let text = "\0";
    try { text = new TextDecoder(as, { fatal: true }).decode(bytes, { stream: isLarge }); } catch { /* It is no text. */ }
    if (text.includes("\0")) throw new Error(file.type.startsWith("image/") ? ONLY_PICTURES : "Only text files and images can be sent.");
    if (isLarge || new Blob([text]).size > TEXT_BYTES) throw new Error("A file has 2 MB at most.");
    return { isImage: false, text };
  }

  // A drawing as it can be shown, or nothing where it is made of more than the
  // parts above. What is shown is what was looked at, and not the text again.
  function drawable(text) {
    // An entity grows while it is read, before anything of it can be counted.
    if (text.length > DRAWING.characters || /<!(?:DOCTYPE|ENTITY)/i.test(text)) return null;
    // In a page a drawing goes without this name, in an image it does not.
    const whole = text.replace(/<svg(?![^>]*\sxmlns=)/, '<svg xmlns="http://www.w3.org/2000/svg"');
    const drawing = new root.DOMParser().parseFromString(whole, "image/svg+xml").documentElement;
    let parts = 0;
    // A marker is shown with each line that names it, so no line in one or
    // around one names another.
    const fits = (part, deep = 0, marker = false, marks = false) => {
      // Dashes are drawn one by one, and there is no end to how many a line can
      // have. It shows as a whole one.
      part.removeAttribute("stroke-dasharray");
      const own = [...part.attributes];
      marker ||= part.tagName === "marker";
      marks ||= own.some(({ name }) => name.startsWith("marker-"));
      return ++parts <= DRAWING.parts && deep < DRAWING.deep && !(marker && marks) && DRAWING.elements.has(part.tagName)
        && own.every(({ name, value }) => DRAWING.attributes.has(name) && !/\\|url\((?!#[\w.-]+\))/i.test(value))
        && [...part.children].every((child) => fits(child, deep + 1, marker, marks));
    };
    return fits(drawing) ? new root.XMLSerializer().serializeToString(drawing) : null;
  }

  // The rows of a CSV file. A quoted cell can hold the separator, the end of a
  // line and, written twice, a quote.
  function rowsOf(text, separator) {
    const ends = new RegExp(`[${separator}\\r\\n]|$`, "g"), rows = [];
    let row = [];
    for (let at = 0; at < text.length; at += 1) {
      let cell = "";
      if (text[at] === '"') {
        let end = at - 1;
        do end = text.indexOf('"', end + 2); while (end >= 0 && text[end + 1] === '"');
        if (end < 0) end = text.length;
        cell = text.slice(at + 1, end).replace(/""/g, '"');
        at = Math.min(end + 1, text.length);
      }
      ends.lastIndex = at;
      const end = ends.exec(text).index;
      row.push(cell + text.slice(at, end));
      at = end;
      if (text[at] === separator) continue;
      if (row.length > 1 || row[0]) rows.push(row);
      row = [];
    }
    if (row.length) rows.push(row);
    return rows;
  }

  // The files of a paste or a drop. A browser can give them twice, or in the
  // second of these alone.
  function filesOf(data) {
    const items = [...(data?.items || [])].filter((item) => item.kind === "file").map((item) => item.getAsFile()).filter(Boolean);
    return items.length ? items : [...(data?.files || [])];
  }

  // The panel of the session on screen. `app` is what it needs of the window:
  // the session, the Replay tabs, what is selected, and menus.
  function createController(app) {
    const { document } = app;
    const $ = (id) => document.getElementById(id);
    const panel = $("agentPanel"), toggle = $("agentToggle"), log = $("agentLog"), text = $("agentText");
    const start = $("agentStart"), working = $("agentWorking"), next = $("agentNext"), about = $("agentAbout"), end = $("agentEnd");
    const asks = text.placeholder;
    // What is in the field of each session: its words, and the images and files.
    const items = new Map(), drafts = new Map(), beside = new Map();
    // What the person wrote and the agent has not come to.
    let unread = [];
    let session = null, conversation = null, mode = "ask", choice = null, busy = false;
    let previous = false, agents = [], last = null, reading = Promise.resolve();
    let pointed = null, leftOut = null;
    // The sessions whose message is on its way.
    const sending = new Set();
    // The lines an empty conversation shows, and the one in a session's field.
    let offered = null;
    const wrote = new Map();
    // When a card last came or changed, and how many messages back the field is.
    let cardAt = 0, back = 0;
    // When the turn that runs began, and what redraws its time.
    let began = 0, clock = null;
    const again = button("", "Try again", tryAgain);

    function make(tag, className, content) {
      const node = document.createElement(tag);
      if (className) node.className = className;
      if (Array.isArray(content)) node.append(...content);
      else if (content) node.textContent = content;
      return node;
    }
    function button(className, label, press) {
      const node = make("button", className, label);
      node.type = "button";
      node.addEventListener("click", press);
      return node;
    }
    const isOpen = () => !panel.classList.contains("hidden");
    const isWaiting = ({ item }) => ["ask", "allow"].includes(item.kind) && item.state === "waiting";
    // The card the keys answer: the one that has waited longest.
    const waitingCard = () => [...items.values()].find(isWaiting);

    async function post(owner, path, body) {
      const response = await app.request("/api/agent/" + path, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ session_id: owner, ...body }),
      });
      if (!response.ok) throw new Error(await response.text() || "Sniper did not take that. Try again.");
      return response;
    }
    // For a press that has nothing more to do than to say what went wrong.
    const tell = (path, body) => post(session, path, body).catch(app.fail);

    // --- What was said ---

    // The tab as it is now: what is edited in Replay is what Send sends. The
    // scheme and the port are in no line of the request, so the title has them.
    function cardRequest(item) {
      const tab = app.tab(item.tab_id);
      const whole = tab?.text || item.method + " " + item.url;
      // Of one that can hold another, the end is what to look at.
      const more = item.holds_another ? 0 : whole.length - CARD_TEXT;
      return {
        origin: tab?.origin || item.url.split("/", 3).join("/"),
        text: more > 0 ? `${whole.slice(0, CARD_TEXT)}\n… ${more.toLocaleString("en-US")} more characters in Replay` : whole,
      };
    }

    // As whom the request on a card goes. It is the tab's here, which the person
    // edits and which can be another one than the agent asked about: so it is
    // asked for each text, once the keys rest, and no name stands meanwhile.
    function asWhom(entry) {
      const { item } = entry, tab = app.tab(item.tab_id);
      if (!tab) return item.sign_in;
      const now = tab.origin + "\n" + tab.text;
      if (entry.asked !== now) {
        const wait = entry.asked === undefined ? 0 : NAME_REST_MS;
        entry.asked = now;
        entry.whom = null;
        root.clearTimeout(entry.asks);
        entry.asks = root.setTimeout(async () => {
          // One that is half typed has none.
          const name = await app.signedInAs(item.tab_id).catch(() => null);
          if (entry.asked !== now) return;
          entry.whom = name;
          drawCard(entry);
        }, wait);
      }
      return entry.whom;
    }

    function askCard(entry) {
      const { item } = entry, name = asWhom(entry);
      const { origin, text: shown } = cardRequest(item);
      const whom = name ? " as " + name : "";
      const again = !item.holds_another && ["GET", "HEAD"].includes(item.method) && "Don't ask again for GET to " + item.host;
      const note = item.holds_another && "Its body can hold a second request. Read it to the end.";
      return { title: "Send this request to " + origin + whom + "?", note, text: shown, button: "Send", again };
    }

    async function answer(entry, reply) {
      const owner = session;
      // What is on the card now, and not what the save below may bring.
      const tab = reply === "skip" ? null : entry.item.tab_id;
      const shown = tab ? app.tab(tab)?.shown : undefined;
      entry.answering = true;
      drawCard(entry);
      try {
        if (tab) await app.save(tab);
        await post(owner, "answer", { item: entry.item.id, answer: reply, shown });
      } catch (error) {
        app.fail(error);
        entry.answering = false;
        drawCard(entry);
      }
    }
    const letThrough = (entry) => answer(entry, entry.always ? "send_and_stop_asking" : "send");

    function drawCard(entry) {
      const { item } = entry;
      if (item.state !== "waiting") {
        const change = item.title?.replace(/\?$/, ""), what = item.method + " " + item.url;
        // The line for the answer follows what was let through.
        const line = {
          skipped: change ? "Skipped: " + change : "Skipped " + what,
          ended: change ? "Not done: " + change : "Not sent: " + what,
        }[item.state];
        entry.node.className = line ? "agent-step" : "hidden";
        entry.node.title = line || "";
        entry.node.replaceChildren(...(line ? [make("span", "", line)] : []));
        return;
      }
      const card = item.kind === "allow"
        ? { title: item.title, text: item.detail.trimEnd(), button: item.button, again: item.again && "Don't ask again about " + item.again }
        : askCard(entry);
      const drawn = JSON.stringify([card, entry.answering]);
      if (entry.drawn === drawn) return;
      entry.drawn = drawn;
      cardAt = Date.now();
      entry.node.className = "agent-card";
      const parts = [make("div", "agent-card-title", card.title)];
      if (card.note) parts.push(make("div", "agent-card-note", card.note));
      if (card.text) parts.push(make("pre", "", card.text));
      if (card.again) {
        const box = make("input", "switch-input");
        box.type = "checkbox";
        box.setAttribute("role", "switch");
        box.checked = !!entry.always;
        box.addEventListener("change", () => { entry.always = box.checked; });
        parts.push(make("label", "agent-card-always", [make("span", "", card.again), box]));
      }
      const actions = [
        button("agent-send-request", card.button, () => letThrough(entry)),
        ...(item.tab_id ? [button("", "Edit", () => app.openTab(item.tab_id))] : []),
        button("", "Skip", () => answer(entry, "skip")),
      ];
      for (const node of actions) node.disabled = !!entry.answering;
      parts.push(make("div", "agent-card-actions", actions));
      entry.node.replaceChildren(...parts);
    }

    // `text` gives it when it is pressed: a block grows while it stands there.
    function copyButton(text) {
      const copy = button("agent-copy", "", async () => {
        try {
          await app.copy(text());
        } catch (error) {
          return app.fail(error);
        }
        copy.classList.toggle("is-copied", true);
        root.setTimeout(() => copy.classList.toggle("is-copied", false), 1500);
      });
      copy.title = "Copy";
      copy.setAttribute("aria-label", "Copy");
      return copy;
    }
    // A block of code, in the colours of its language. It keeps its lines while
    // it grows: with each word the last one alone is read, drawn and laid out.
    function codeBlock(text, word, kept = {}) {
      if (kept.word !== word) {
        const language = root.SniperAgentCode?.codeLanguage(word, app.code), pre = make("pre");
        const name = language ? [make("span", "agent-code-name", language.name)] : [];
        const node = make("div", "agent-code" + (language ? " is-named" : ""), [...name, pre, copyButton(() => kept.text)]);
        Object.assign(kept, { word, language, pre, node, lines: [] });
      }
      const { language, pre, lines } = kept, next = text.split("\n");
      const changed = lines.findIndex((line, at) => line.text !== next[at]);
      for (const { node } of changed < 0 ? [] : lines.splice(changed)) node.remove();
      for (const text of next.slice(lines.length)) {
        const { tokens, open } = language?.read(text, lines.at(-1)?.open) || { tokens: [] };
        const parts = [];
        let at = 0;
        for (const { cls, from, to } of tokens) {
          parts.push(document.createTextNode(text.slice(at, from)), make("span", cls, text.slice(from, to)));
          at = to;
        }
        const node = make("span", "", [...parts, document.createTextNode(text.slice(at) + "\n")]);
        pre.append(node);
        lines.push({ text, open, node });
      }
      kept.text = text;
      return kept.node;
    }
    // Leaves what is in its place already where it is: taken out and put back,
    // a block of code would lose where it is scrolled to.
    function place(node, children) {
      children.forEach((child, at) => {
        const now = node.children[at];
        if (!now) node.append(child);
        else if (now !== child) now.replaceWith(child);
      });
      for (const rest of [...node.children].slice(children.length)) rest.remove();
    }
    // What the parts of an answer are here. An image stays the same node while
    // the answer goes on, or it would be text again for a moment with each word,
    // and so does a block of code.
    function answers({ images, blocks }) {
      let at = 0, nth = 0;
      const kept = (text, made) => {
        const key = at++ + text;
        if (!images.has(key)) images.set(key, made());
        return images.get(key);
      };
      return {
        number: (part) => button("agent-number", part, () => app.openNumber(Number(part.slice(1))).catch(app.fail)),
        picture: (part, words, number) => kept(part, () => shows(
          make("span", "", part), "agent-shown", `/api/agent/captured/${number}?session_id=${session}`, words || "Image")),
        code: (text, word, whole) => (word === "svg" && whole ? kept(text, () => drawing(text)) : codeBlock(text, word, blocks[nth++] ||= {})),
      };
    }

    // A drawing the agent made. It is only ever the source of an image: there a
    // browser runs nothing of it and reads nothing from elsewhere.
    function drawing(text) {
      const drawn = drawable(text);
      if (!drawn) return codeBlock(text, "svg");
      const source = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(drawn);
      return make("div", "", [shows(codeBlock(text, "svg"), "agent-shown is-drawing", source, "Drawing", text)]);
    }

    // The images that were loaded since the last frame. One by one, each would have
    // the whole log laid out again: a thousand held the window for seconds.
    let loaded = [];
    function showLoaded() {
      const follow = atEnd();
      for (const [text, shown] of loaded) {
        text.classList.toggle("hidden", true);
        shown.classList.toggle("hidden", false);
      }
      loaded = [];
      if (follow) toEnd();
    }

    // An image in the place of `text` once it is read. What is none stays text.
    function shows(text, className, source, ...name) {
      const image = make("img"), shown = button(className + " hidden", "", () => app.showImage(source, ...name));
      shown.setAttribute("aria-label", name[0]);
      shown.append(image);
      image.alt = "";
      image.addEventListener("load", () => { if (loaded.push([text, shown]) === 1) root.requestAnimationFrame(showLoaded); });
      image.src = source;
      return make("span", "", [text, shown]);
    }

    // Small, and large with a click.
    function picture(source, at) {
      const name = "Image " + (at + 1), image = make("img");
      image.src = source;
      image.alt = "";
      const node = button("agent-image", "", () => app.showImage(source, name));
      node.setAttribute("aria-label", name);
      node.append(image);
      return node;
    }
    const pictureUrl = (id) => `/api/agent/picture/${id}?session_id=${session}`;
    // Who wrote it, where that was an agent outside Sniper: with the glyph a
    // Replay tab has for the name.
    function sender(name) {
      const mark = make("span", "session-actor");
      mark.title = "Sent by " + name;
      mark.setAttribute("role", "img");
      mark.setAttribute("aria-label", mark.title);
      mark.setAttribute("data-actor", name);
      return mark;
    }
    // A file of the conversation: a click shows it, and Save gives it as it is.
    const fileUrl = (id) => `/api/agent/file?session_id=${session}&file=${id}`;
    function fileParts(file) {
      const url = fileUrl(file.id);
      const open = button("agent-file-open", "", () => openFile(file, url).catch(app.fail)), save = make("a", "", "Save");
      open.append(glyph(PAGE), make("span", "", file.name), make("small", "", app.size(file.size)));
      Object.assign(save, { href: url, download: file.name });
      save.setAttribute("aria-label", "Save " + file.name);
      return [open, save];
    }
    async function readKept(url) {
      const response = await app.request(url);
      if (!response.ok) throw new Error("This file could not be read.");
      return response.text();
    }
    async function openFile({ name }, url) {
      const text = await readKept(url);
      app.showFile({ name, text, url, ...view(name, text) });
    }
    // What a file is shown as, by its ending. A page has nothing here: the
    // window draws it as Render does.
    function view(name, text) {
      const ending = name.split(".").pop().toLowerCase();
      if (["html", "htm"].includes(ending)) return { shown: null };
      if (["csv", "tsv"].includes(ending)) return table(rowsOf(text, ending === "csv" ? "," : "\t"));
      if (text.length > READ_FOR_LOOKS) return { shown: make("div", "agent-code", [make("pre", "", text)]) };
      if (["md", "markdown"].includes(ending)) {
        return { shown: make("div", "agent-agent", prose(text, make, { ...answers({ images: new Map(), blocks: [] }), isFile: true })) };
      }
      if (ending === "svg") return { shown: drawing(text) };
      const kept = {};
      codeBlock(text, ending, kept);
      return { shown: make("div", "agent-code", [kept.pre]) };
    }
    function table(rows) {
      const { length } = rows, count = Math.max(0, length - 1), columns = rows.reduce((most, row) => Math.max(most, row.length), 0);
      const said = (all, most, word) => (all > most ? `the first ${most} of ` : "") + `${all.toLocaleString()} ${word}${all === 1 ? "" : "s"}`;
      const says = [said(count, TABLE.rows, "row"), ...(columns > TABLE.columns ? [said(columns, TABLE.columns, "column")] : [])].join(", ");
      const nodes = rows.slice(0, TABLE.rows + 1).map((row, at) => make("tr", "",
        row.slice(0, TABLE.columns).map((cell) => make(at ? "td" : "th", "", cell))));
      return { shown: make("div", "agent-table", [make("table", "", nodes)]), says: says[0].toUpperCase() + says.slice(1) };
    }

    const written = ({ about, text, from, pictures = [], files = [] }) => [
      ...(about ? [make("span", "agent-about", about)] : []),
      ...(pictures.length ? [make("div", "agent-images", pictures.map((id, at) => picture(pictureUrl(id), at)))] : []),
      ...files.map((file) => make("div", "agent-file", fileParts(file))),
      ...(from ? [sender(from)] : []),
      make("span", "", text),
    ];

    function draw(entry) {
      const { item, node } = entry;
      if (["ask", "allow"].includes(item.kind)) return drawCard(entry);
      node.className = "agent-" + (item.file ? "file" : item.kind);
      // Its line can be cut.
      if (item.kind === "step") node.title = item.text;
      if (item.kind === "agent") {
        // The answer a turn ended with can be copied as the agent wrote it.
        const done = item.took === undefined ? []
          : [make("div", "agent-done", [copyButton(() => item.text), make("span", "", "Worked for " + duration(item.took))])];
        entry.kept ||= { images: new Map(), blocks: [] };
        place(node, [...prose(item.text, make, answers(entry.kept)), ...done]);
      } else if (item.file) {
        node.replaceChildren(...fileParts(item.file));
      } else if (item.kind === "step" && (item.record_id || item.tab_id || item.screen)) {
        node.replaceChildren(button("agent-link", item.text, () => goTo(item)));
      } else {
        node.replaceChildren(...written(item));
      }
    }

    // Steps that stand together go into one line where they stood, which opens on
    // them, once something else was said, asked or written after them. What
    // calls the result has moved the rest by then: that slides from where it was.
    function foldSteps(slides) {
      const over = [];
      let steps = [];
      const end = () => {
        // One alone would only change places with the line. The keyboard can be
        // on a step, and would lose its place.
        const more = steps.length > 1 && steps.length >= (steps[0].fold?.children.length || 0);
        if (more && !steps.some(({ node }) => node.querySelector?.(":focus-visible"))) over.push(steps);
        steps = [];
      };
      for (const entry of items.values()) {
        if (entry.item.kind === "step" && !entry.item.stays) steps.push(entry);
        // A card that was sent has no line of its own.
        else if (entry.node.className !== "hidden") end();
      }
      if (!busy) end();
      if (!over.length || isChosen()) return () => {};
      const settle = slides ? app.trackMoves(log, ":scope > *", (node) => node) : () => {};
      for (const steps of over) foldInto(steps);
      return settle;
    }
    function foldInto(steps) {
      const [first] = steps;
      if (!first.fold) {
        const fold = first.fold = make("details", "agent-fold", [make("summary")]);
        fold.open = app.keepsSteps();
        // As the person puts it, it stays.
        fold.children[0].addEventListener("click", () => { first.byHand = true; });
        fold.addEventListener("toggle", drawEnd);
        log.insertBefore(fold, first.node);
      }
      const [summary] = first.fold.children, says = whatWasDone(steps.map(({ item }) => item));
      summary.replaceChildren(make("span", "", says));
      summary.title = says;
      first.fold.append(...steps.slice(first.fold.children.length - 1).map(({ node }) => node));
      // What a card kept apart from these had a line of its own.
      for (const step of steps.slice(1)) {
        step.fold?.remove();
        step.fold = null;
      }
    }
    // Whether some of the log is selected, which a line that folds would take away.
    function isChosen() {
      const chosen = document.getSelection?.();
      return !!chosen && !chosen.isCollapsed && log.contains(chosen.anchorNode);
    }
    // What is read stays where it is on screen.
    function openSteps() {
      const follow = atEnd(), top = log.getBoundingClientRect().top;
      const read = [...log.children].find((node) => node.getBoundingClientRect().bottom > top);
      const was = read?.getBoundingClientRect().top;
      for (const { fold, byHand } of items.values()) if (fold && !byHand) fold.open = app.keepsSteps();
      if (follow) toEnd();
      else if (read) log.scrollTop += read.getBoundingClientRect().top - was;
    }

    function drawUnread(now = []) {
      const more = now.length > unread.length;
      unread = now;
      const nodes = now.map((words) => make("div", "agent-you", written(words)));
      $("agentUnread").replaceChildren(...nodes);
      $("agentUnread").classList.toggle("hidden", !now.length);
      if (more) app.slideIn(nodes[nodes.length - 1], "0, 8px");
    }

    // The agent shows some by itself, while the person types.
    function goTo(step, byItself = false) {
      if (step.record_id) app.openRecord(step.record_id, byItself);
      else if (step.tab_id) app.openTab(step.tab_id, byItself);
      else app.openScreen(step.screen, step.item_id, byItself);
    }

    // What is offered after the last turn: nothing where it sent no request or
    // was stopped, and no second finding where it wrote one.
    function nextSteps() {
      // Not findLastIndex: the first WebKit of macOS 12 is without it.
      let sent = false, found = false, stopped = false;
      for (const { item } of items.values()) {
        if (item.kind === "you") sent = found = stopped = false;
        else if (item.kind !== "step") continue;
        else if (item.record_id && item.tab_id) sent = true;
        else if (item.record_id && item.text.startsWith("Added the finding ")) found = true;
        else if (item.stays && item.text === "Stopped") stopped = true;
      }
      return sent && !stopped ? NEXT.filter((words) => !found || words !== NEXT[0]) : [];
    }

    // The last message once more, about the request it was about and not the one
    // on screen now. What was said names that by its label alone.
    function tryAgain() {
      const { text: words, from, about: label, pictures: ids = [], files = [] } = [...items.values()].map(({ item }) => item).filter((item) => item.kind === "you").pop();
      const [, kind, number] = label?.match(/^(#|Replay )(\d+)/) || [];
      const at = kind ? { label, [kind === "#" ? "request" : "tab"]: Number(number) } : null;
      const shown = [...ids.map((id) => ({ isImage: true, url: pictureUrl(id) })), ...files.map(({ id, name }) => ({ name, url: fileUrl(id) }))];
      say(words, at, shown, from);
    }

    // An image as it is sent. One in the field has its bytes in its address,
    // one of an earlier message is read again.
    async function bytesOf({ url }) {
      if (url.startsWith("data:")) return url.split(",")[1];
      const response = await app.request(url);
      if (!response.ok) throw new Error("An image of this message could not be read.");
      return inBase64(await response.blob());
    }

    function drawTime() {
      const seconds = busy ? Math.floor((Date.now() - began) / 1000) : 0;
      $("agentWorkingTime").textContent = seconds < 10 ? "" : duration(seconds);
    }

    // Everything around what was said.
    function render() {
      const waiting = !!waitingCard();
      const failed = [...items.values()].pop()?.item.kind === "error";
      const steps = failed ? [again.textContent] : nextSteps();
      for (const node of next.children) node.classList.toggle("hidden", !steps.includes(node.textContent));
      working.classList.toggle("hidden", !busy || waiting);
      if (!busy) { root.clearInterval(clock); clock = null; }
      else if (!clock) clock = root.setInterval(drawTime, 1000);
      drawTime();
      // What is written then skips the card.
      text.placeholder = waiting ? "Say what to do instead" : asks;
      next.classList.toggle("hidden", busy || !steps.length);
      start.classList.toggle("hidden", items.size > 0);
      log.setAttribute("aria-busy", String(busy));
      $("agentMode").textContent = MODES.find(([key]) => key === mode)[1];
      $("agentMode").classList.toggle("is-unasked", mode === "never");
      drawSend();
      toggle.classList.toggle("is-waiting", waiting && !isOpen());
      toggle.title = waiting && !isOpen() ? "Agent: waiting for you" : "Agent";
      toggle.setAttribute("aria-label", toggle.title);
      toggle.setAttribute("aria-expanded", String(isOpen()));
      renderChoice();
    }

    // What is typed goes to it while it works too. With nothing typed the
    // button stops it.
    const stops = () => busy && !text.value.trim() && !held().length;
    function drawSend() {
      const send = $("agentSend");
      send.classList.toggle("is-stop", stops());
      send.title = stops() ? "Stop" : "Send";
      send.setAttribute("aria-label", send.title);
    }

    function clear() {
      for (const { node, fold } of items.values()) {
        node.remove();
        fold?.remove();
      }
      items.clear();
      drawUnread();
    }

    // What the event stream brings: all of a conversation first, then what changed.
    function apply(changes) {
      const live = changes.conversation === conversation;
      const follow = !live || atEnd();
      if (!live) clear();
      ({ conversation, mode, working: busy, choice = null, previous = false } = changes);
      // The same start comes out a little different with each change.
      const start = Date.now() - (changes.working_ms || 0);
      if (Math.abs(start - began) > 1000) began = start;
      const done = changes.items.filter((item) => live && item.kind === "step" && !items.has(item.id));
      for (const item of changes.items) {
        let entry = items.get(item.id);
        if (!entry) {
          entry = { node: make("div") };
          items.set(item.id, entry);
          log.insertBefore(entry.node, working);
          // What the agent has come to only moves up.
          const moved = item.kind === "you" && unread.some((words) => words.text === item.text);
          if (live && !moved) app.slideIn(entry.node, "0, 8px");
        }
        entry.item = item;
        draw(entry);
      }
      // Not under who has scrolled up to read them.
      const settle = follow && foldSteps(live);
      drawUnread(changes.unread);
      render();
      if (follow) { toEnd(); settle(); }
      else drawEnd();
      // Only what it does now: what it did before moves nothing.
      for (const step of done) {
        if (step.show) goTo(step, true);
        else if (step.screen) app.changed(step.screen);
      }
    }
    const atEnd = () => log.scrollHeight - log.scrollTop - log.clientHeight < 48;
    function toEnd() {
      log.scrollTop = log.scrollHeight;
      drawEnd();
    }
    // How far the card is below the top of what is in view.
    const below = (entry) => entry.node.getBoundingClientRect().top - log.getBoundingClientRect().top;
    function toCard(entry) {
      log.scrollTop += below(entry) - 16;
      // It is seen from now on.
      cardAt = Date.now();
      drawEnd();
    }
    // Whether the line that says what it asks is in view.
    const isSeen = (entry) => below(entry) >= 0 && below(entry) + 32 <= log.clientHeight;

    // For who has scrolled up: the way back, or to the card that waits.
    let endSays = "";
    function drawEnd() {
      const waiting = !!waitingCard();
      const says = atEnd() ? "" : waiting ? "Waiting for you" : "Go to the end";
      if (says === endSays) return;
      const comes = !endSays;
      endSays = says;
      end.classList.toggle("hidden", !says);
      end.classList.toggle("is-waiting", waiting);
      end.textContent = waiting ? says : "";
      end.title = waiting ? "" : says;
      end.setAttribute("aria-label", says);
      if (comes) app.slideIn(end, "0, 8px");
    }

    // The session on screen. What was typed for another one stays with it.
    function show(id) {
      if (id === session) return;
      drafts.set(session, text.value);
      text.value = drafts.get(id) || "";
      session = id;
      conversation = choice = null;
      mode = "ask";
      busy = previous = false;
      clear();
      drawHeld();
      render();
      drawEnd();
      point();
    }

    // --- Who answers ---

    const chosen = () => choice || last || {};
    const chosenAgent = () => agents.find((agent) => agent.id === chosen().agent) || agents[0];
    function chosenModel() {
      const agent = chosenAgent();
      const id = chosen().model || agent?.model;
      return agent?.models.find((model) => model.id === id) || (id ? { id, name: id, efforts: [] } : null);
    }
    // "daybreakBlue" is Codex's word; no list of such names is kept here.
    const access = (word) => word.charAt(0).toUpperCase() + word.slice(1).replace(/[A-Z]/g, " $&");
    const modelLabel = (model) => model.name + (model.access ? " · " + access(model.access) : "");
    const chosenEffort = () => chosen().effort || chosenModel()?.effort;
    // Undefined for a model that has one speed.
    const chosenFast = () => chosen().fast ?? chosenModel()?.fast;

    function renderChoice() {
      const model = chosenModel(), effort = chosenEffort();
      $("agentModel").textContent = (model && modelLabel(model)) || chosenAgent()?.name || "";
      $("agentModel").setAttribute("data-actor", chosenAgent()?.id || "");
      $("agentEffort").textContent = (effort ? effortLabel(effort) : "Effort") + (chosenFast() ? " · Fast" : "");
      $("agentEffort").classList.toggle("hidden", !model?.efforts.length);
    }

    async function choose(next) {
      const of = session;
      try {
        // The next conversation starts with it too, in any session.
        last = await (await post(of, "choice", next)).json();
        if (session === of) choice = last;
        renderChoice();
      } catch (error) {
        app.fail(error);
      }
    }

    // Every program with its models: one press is enough for any of them.
    function pickerPrograms() {
      const now = chosenAgent(), model = chosenModel();
      return agents.map((agent) => {
        const on = agent === now;
        // The effort and the speed go along inside a program. Another one has its own.
        const pick = (id) => () => choose({ ...(chosenAgent() === agent ? chosen() : {}), agent: agent.id, model: id });
        const rows = agent.models.map((each) => ({
          label: each.name,
          detail: [each.access && access(each.access), each.id === agent.model && "Default"].filter(Boolean).join(" · "),
          on: on && each.id === model?.id,
          pick: pick(each.id),
        }));
        // Chosen before and not in the list, or no list: the program knows better.
        if (on && model && !rows.some((row) => row.on)) rows.push({ label: model.name, on: true, pick: pick(model.id) });
        if (!rows.length) rows.push({ label: "Default", on, pick: pick(undefined) });
        return { id: agent.id, name: agent.name, error: agent.error, on, rows };
      });
    }

    // The speed is here and not in the menu of models, whose list is long
    // enough to put it out of sight.
    function effortMenu() {
      const effort = chosenEffort(), fast = chosenFast();
      const row = (label, on, change) => ({ label, on, pick: () => choose({ ...chosen(), ...change }) });
      const efforts = { label: "Effort", rows: chosenModel().efforts.map((level) => row(effortLabel(level), level === effort, { effort: level })) };
      if (fast === undefined) return [efforts];
      return [efforts, { label: "Speed", rows: [row("Standard", !fast, { fast: false }), row("Fast", fast, { fast: true })] }];
    }

    // Asks which programs there are. `models` starts them to read their lists:
    // the "old" ones, or "all".
    function read(models) {
      reading = app.request("/api/agent" + (models ? "?models=" + models : "")).then(async (response) => {
        if (!response.ok) throw new Error("The agents could not be read.");
        const found = await response.json();
        agents = found.agents;
        last = found.choice || null;
        for (const node of [toggle, $("askAgentButton")]) node.classList.toggle("hidden", !agents.length);
        renderChoice();
      });
      return reading;
    }

    // --- What the person writes ---

    // The request on screen goes with the message, until it is taken off.
    function point() {
      const at = isOpen() ? app.pointed() : null;
      if (at?.key !== leftOut) leftOut = null;
      pointed = at && !leftOut ? at : null;
      // The line takes its height from the log.
      const follow = about.classList.contains("hidden") === !!pointed && atEnd();
      about.classList.toggle("hidden", !pointed);
      $("agentAboutLabel").textContent = pointed?.label || "";
      if (follow) toEnd();
      drawStarts();
    }

    function drawStarts() {
      const lines = STARTS[pointed && !pointed.blank ? "request" : app.hasTraffic() ? "traffic" : "nothing"];
      // Drawn again, the line with the focus would lose it.
      if (lines === offered) return;
      offered = lines;
      start.replaceChildren(...lines.map(([path, line]) => {
        const node = button("session-sidebar-action", "", () => write(plain(line), line !== plain(line)));
        node.append(glyph(path), make("span", "", line));
        return node;
      }));
    }

    function glyph(path) {
      const [svg, line] = ["svg", "path"].map((tag) => document.createElementNS("http://www.w3.org/2000/svg", tag));
      for (const [name, value] of [["viewBox", "0 0 24 24"], ["aria-hidden", "true"]]) svg.setAttribute(name, value);
      line.setAttribute("d", path);
      svg.append(line);
      return svg;
    }

    // Puts a line in the field, where the one before it was. What the person
    // wrote stays.
    function write(words, goesOn) {
      const now = text.value, before = wrote.get(session);
      if (before && now.includes(before)) text.value = now.replace(before, words);
      else text.value = now + (/\S$/.test(now) ? " " : "") + words;
      if (goesOn && text.value.endsWith(words)) text.value += " ";
      wrote.set(session, words);
      fit();
      text.focus();
    }

    // The field takes its height from the conversation, whose end stays in view.
    function fit(follow = atEnd()) {
      if (!text.value) wrote.delete(session);
      text.style.height = "auto";
      // It leaves out the part of a pixel, for which a scrollbar would come.
      text.style.height = Math.min(text.scrollHeight + 1, 160) + "px";
      if (follow) toEnd();
      drawSend();
    }

    // Puts an earlier message in the field, or a later one. False once the
    // person has changed it: the arrows move in the text then.
    function recall(step) {
      const said = [...items.values()].map(({ item }) => item).filter((item) => item.kind === "you");
      const texts = [...said, ...unread].filter((message) => !message.from).map((message) => message.text).filter(Boolean);
      if (!text.value) back = 0;
      else if (!back || text.value !== texts[texts.length - back]) return false;
      const to = Math.min(back + step, texts.length);
      if (to < 0 || (!to && !back)) return false;
      back = to;
      text.value = back ? texts[texts.length - back] : "";
      fit();
      return true;
    }

    const held = (of = session) => beside.get(of) || [];
    function hold(of, now) {
      beside.set(of, now);
      if (of === session) drawHeld();
    }

    function drawHeld() {
      const now = held(), row = $("agentImages"), follow = atEnd(), images = now.filter((each) => each.isImage);
      row.replaceChildren(...now.map((each) => {
        const at = images.indexOf(each);
        const remove = button("", "×", () => {
          hold(session, held().filter((other) => other !== each));
          text.focus();
        });
        remove.title = "Remove " + (each.isImage ? "image " + (at + 1) : each.name);
        remove.setAttribute("aria-label", remove.title);
        if (!each.isImage) return make("span", "agent-chip", [make("span", "", each.name), remove]);
        // Its place is there while it is read.
        return make("span", "", [...(each.url ? [picture(each.url, at)] : []), remove]);
      }));
      row.classList.toggle("hidden", !now.length);
      fit(follow);
    }

    function add(files) {
      const of = session, room = PICTURES.most - held().length;
      if (files.length > room) app.fail(new Error(`A message takes ${PICTURES.most} images and files at most.`));
      const more = files.slice(0, room).map((file) => {
        const each = { name: file.name, isImage: file.type.startsWith("image/") };
        each.ready = readFile(file, app.openImage).then((its) => {
          Object.assign(each, its);
          hold(of, held(of));
          return true;
        }).catch((error) => {
          hold(of, held(of).filter((other) => other !== each));
          app.fail(error);
        });
        return each;
      });
      hold(of, [...held(), ...more]);
    }

    // What is in the field. An Enter can come before a file is read. With one
    // that cannot be, all of it stays; one that comes later is for the next.
    async function sayField() {
      const of = session, shown = held();
      const read = await Promise.all(shown.map((each) => each.ready));
      if (of === session && read.every(Boolean)) say(text.value, pointed, shown.filter((each) => held().includes(each)));
    }

    // `from` is who wrote it, where that is not the person.
    async function say(words, at = pointed, shown = [], from) {
      const owner = session;
      if (!(words.trim() || shown.length) || sending.has(owner) || !owner) return;
      sending.add(owner);
      try {
        // The agent reads the tab as it was saved.
        if (at?.tab) await app.save();
        const images = await Promise.all(shown.filter((each) => each.isImage).map(bytesOf));
        const files = await Promise.all(shown.filter((each) => !each.isImage).map(async ({ name, text, url }) => ({ name, text: text ?? await readKept(url) })));
        await post(owner, "message", {
          text: words,
          from,
          about: at ? { label: at.label, request: at.request, tab: at.tab } : undefined,
          // The words of a button are English, whatever the person speaks.
          language: !from && (!words.trim() || BUTTONS.some((each) => words.includes(each))) ? app.language : undefined,
          pictures: images.length ? images : undefined,
          files: files.length ? files : undefined,
        });
        hold(owner, held(owner).filter((each) => !shown.includes(each)));
        if (owner === session) {
          if (text.value === words) { text.value = ""; fit(); }
          // A second click would say it twice.
          next.classList.toggle("hidden", true);
          toEnd();
        } else if (drafts.get(owner) === words) drafts.delete(owner);
      } catch (error) {
        app.fail(error);
      }
      sending.delete(owner);
    }

    function open(shown) {
      panel.classList.toggle("hidden", !shown);
      render();
      if (!shown) return;
      read("old").catch(app.fail);
      point();
      fit();
      toEnd();
      // Still past the window's edge: brought into view, it would not slide in.
      text.focus({ preventScroll: true });
    }

    toggle.addEventListener("click", () => open(!isOpen()));
    function modeMenu() {
      const may = {
        label: "Permission",
        rows: MODES.map(([key, label]) => ({ label, on: key === mode, pick: () => tell("settings", { mode: key }) })),
      };
      if (!chosenAgent()?.helpers) return [may];
      const helpers = !!chosen().helpers;
      return [may, { rows: [{
        label: "Subagents", on: helpers, check: true, pick: () => choose({ ...chosen(), agent: chosenAgent().id, helpers: !helpers }),
      }] }];
    }
    const moreMenu = () => [{ rows: [
      ...(items.size ? [{ label: "New conversation", pick: () => tell("new") }] : []),
      ...(previous ? [{ label: "Previous conversation", pick: () => tell("previous") }] : []),
    ] }, { rows: [
      { label: "Add file", pick: () => $("agentAddFile").click() },
      { label: "Keep steps open", on: app.keepsSteps(), check: true, pick: () => { app.keepSteps(!app.keepsSteps()); openSteps(); } },
    ] }].filter(({ rows }) => rows.length);
    for (const [id, sections] of [["agentMode", modeMenu], ["agentMore", moreMenu], ["agentEffort", effortMenu]]) {
      $(id).addEventListener("click", (event) => {
        // The document closes a menu on any click that reaches it.
        event.stopPropagation();
        app.menu($(id), sections());
      });
    }
    $("agentModel").addEventListener("click", async (event) => {
      event.stopPropagation();
      // The programs may still be giving their lists.
      await reading.catch(() => {});
      // A list is kept for a while. Whoever signed in or changed a setting of
      // the program since has it read again.
      app.pick($("agentModel"), pickerPrograms(), () => read("all").then(pickerPrograms));
    });
    $("agentAboutRemove").addEventListener("click", () => {
      leftOut = pointed?.key ?? null;
      point();
      text.focus();
    });
    // Send is Stop once it is pressed, and a double click would stop what it began.
    $("agentSend").addEventListener("click", (event) => { if (event.detail > 1) event.preventDefault(); });
    $("agentForm").addEventListener("submit", (event) => {
      event.preventDefault();
      if (stops()) tell("stop");
      else sayField();
    });
    $("agentAddFile").addEventListener("change", () => {
      add([...$("agentAddFile").files]);
      // The same file can be chosen again.
      $("agentAddFile").value = "";
      text.focus();
    });
    // Words are pasted as ever, also those that come with a file: a spreadsheet
    // gives a picture of its cells beside them, and a document a page. A copied
    // file can have its own name as words.
    panel.addEventListener("paste", (event) => {
      const data = event.clipboardData, files = filesOf(data);
      if (!files.length) return;
      const words = data.getData("text/plain"), isImage = files.some((file) => file.type.startsWith("image/"));
      const areNames = words.trim().split(/\s*\n/).every((line) => files.some(({ name }) => name && line.endsWith(name)));
      if (words && (isImage ? /<table\b/i.test(data.getData("text/html")) : !areNames)) return;
      event.preventDefault();
      add(files);
    });
    // A file that is dropped beside the panel would open in the place of
    // Sniper, also on a field that cannot be written in. An editor takes one as
    // its text.
    for (const kind of ["dragover", "drop"]) {
      document.addEventListener(kind, (event) => {
        const { target, dataTransfer: data } = event;
        const here = !!target?.closest?.("#agentPanel");
        if (![...(data?.types || [])].includes("Files") || !here && target?.closest?.(":read-write")) return;
        event.preventDefault();
        data.dropEffect = here ? "copy" : "none";
        if (here && kind === "drop") add(filesOf(data));
      });
    }
    // A frame with a page would take the file, and has no script to refuse it. A
    // file comes from outside the window and no mouse moves with it, so a frame
    // is left out from when the pointer leaves until it moves here again.
    const page = document.documentElement;
    page.addEventListener("mouseleave", () => page.classList.toggle("is-pointer-away", true));
    document.addEventListener("mousemove", () => page.classList.toggle("is-pointer-away", false));
    log.addEventListener("scroll", drawEnd);
    end.addEventListener("click", () => {
      const card = waitingCard(), settle = foldSteps(true);
      if (card) toCard(card); else toEnd();
      settle();
      // It goes out of sight, and the keys that answer the card are the field's.
      text.focus({ preventScroll: true });
    });
    text.addEventListener("input", () => fit());
    text.addEventListener("keydown", (event) => {
      // An Enter that ends a composition belongs to it, and WebKit reports it
      // after the composition is over, as key code 229.
      if (event.isComposing || event.keyCode === 229) return;
      const enter = event.key === "Enter" && !event.shiftKey, escape = event.key === "Escape";
      const card = !text.value && !held().length && waitingCard();
      if (card && (enter || escape)) {
        event.preventDefault();
        if (event.repeat || card.answering) return;
        if (escape) answer(card, "skip");
        else if (!isSeen(card)) toCard(card);
        else if (Date.now() - cardAt >= CARD_SEEN_MS) letThrough(card);
        return;
      }
      const arrow = { ArrowUp: 1, ArrowDown: -1 }[event.key];
      const plain = !(event.shiftKey || event.altKey || event.ctrlKey || event.metaKey);
      if (arrow && plain && !waitingCard() && recall(arrow)) event.preventDefault();
      // Held down, the one that skipped a card would go on to stop the run.
      if (escape && busy && !event.repeat) tell("stop");
      if (!enter) return;
      event.preventDefault();
      // One held down on a line of an empty conversation goes on in the field.
      if (!event.repeat) sayField();
    });
    next.append(...NEXT.map((words) => button("", words, () => say(words))), again);
    // A selection changes by a click or a key, wherever it is made; this runs
    // after what they do.
    for (const kind of ["click", "keyup"]) {
      document.addEventListener(kind, () => { if (isOpen()) root.setTimeout(point, 0); });
    }

    return {
      apply,
      show,
      point,
      start: () => read().catch(() => {}),
      toggle: () => open(!isOpen()),
      isWorking: () => busy,
      openSteps,
      isThere: () => agents.length > 0,
      // Opens beside what is on screen, to be asked about it.
      ask() {
        leftOut = null;
        if (!isOpen()) return open(true);
        point();
        text.focus();
      },
      // A Replay tab changed, and a card may show it.
      tabsChanged() {
        for (const entry of items.values()) {
          if (entry.item.kind === "ask" && entry.item.state === "waiting") drawCard(entry);
        }
        drawEnd();
      },
    };
  }

  const api = { createController, drawable, fitImage, prose };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperAgent = api;
})(typeof window === "undefined" ? globalThis : window);
