(function (root) {
  "use strict";
  const MODES = [["look", "Look only"], ["ask", "Ask before sending"], ["scope", "Send in Scope"], ["any", "Ask before risky changes"]];
  const EFFORTS = { xhigh: "Extra high" };
  // Offered after a turn that sent something.
  const NEXT = ["Write up as finding", "Check other endpoints"];
  // Characters of a request in its card; the Replay tab has the rest.
  const CARD_TEXT = 6000;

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
  // thing that leads somewhere: `number` makes its node.
  function inline(text, make, number) {
    const parts = text.split(/(`[^`\n]+`|\*\*(?:[^*]|\*(?!\*))+\*\*|#\d{1,9}(?!\w))/);
    return parts.map((part, at) => {
      if (!part) return null;
      if (/^`[^`]+`$/.test(part)) return make("code", "", part.slice(1, -1));
      if (/^\*\*[^]+\*\*$/.test(part)) return make("strong", "", inline(part.slice(2, -2), make, number));
      if (number && /^#\d+$/.test(part) && /(?:^|[\s([,–-])$/.test(parts[at - 1])) return number(part);
      return make("span", "", part);
    }).filter(Boolean);
  }

  // `number` and `code` make the nodes of a request's number and of a block of
  // code, where these do something.
  function prose(text, make, { number, code = (text) => make("pre", "", text) } = {}) {
    const words = (text) => inline(text, make, number);
    const lines = text.split("\n"), blocks = [];
    const cells = (line) => line.trim().replace(/^\||\|$/g, "").split("|").map((cell) => cell.trim());
    let list = null, paragraph = [];
    const endParagraph = () => {
      if (paragraph.length) blocks.push(make("p", "", words(paragraph.join("\n"))));
      paragraph = [];
    };
    for (let at = 0; at < lines.length; at += 1) {
      const line = lines[at];
      const item = line.match(/^(\s*)(?:[-*•]|(\d{1,4})[.)])\s+(.*)$/);
      if (item) {
        endParagraph();
        const tag = item[2] ? "ol" : "ul";
        const nested = item[1].length > 1;
        if (!list || (list.tag !== tag && !nested)) {
          list = { tag, node: make(tag, "") };
          if (item[2]) list.node.setAttribute("start", item[2]);
          blocks.push(list.node);
        }
        list.node.append(make("li", nested ? "is-nested" : "", words(item[3])));
        continue;
      }
      // Blank lines are between the items of one list too.
      if (!line.trim()) { endParagraph(); continue; }
      list = null;
      if (/^\s*```/.test(line)) {
        endParagraph();
        const block = [];
        for (at += 1; at < lines.length && !/^\s*```/.test(lines[at]); at += 1) block.push(lines[at]);
        blocks.push(code(block.join("\n")));
      } else if (/^\s*\|/.test(line) && /^\s*\|?[\s:|-]*-[\s:|-]*$/.test(lines[at + 1] || "")) {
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

  // The panel of the session on screen. `app` is what it needs of the window:
  // the session, the Replay tabs, what is selected, and menus.
  function createController(app) {
    const { document } = app;
    const $ = (id) => document.getElementById(id);
    const panel = $("agentPanel"), toggle = $("agentToggle"), log = $("agentLog"), text = $("agentText");
    const working = $("agentWorking"), next = $("agentNext"), about = $("agentAbout");
    const items = new Map(), drafts = new Map();
    // What was written while it worked, by session. It goes when the agent is done.
    // shortcut: only while this window is open; the server would have to hold it to do better.
    const held = new Map();
    let session = null, conversation = null, mode = "ask", choice = null, busy = false;
    let agents = [], last = null, reading = Promise.resolve();
    let pointed = null, leftOut = null, sending = false;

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
    const waits = () => [...items.values()].some(isWaiting);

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
      const more = whole.length - CARD_TEXT;
      return {
        origin: tab?.origin || item.url.split("/", 3).join("/"),
        text: more > 0 ? `${whole.slice(0, CARD_TEXT)}\n… ${more.toLocaleString("en-US")} more characters in Replay` : whole,
      };
    }

    function askCard(item) {
      const { origin, text: shown } = cardRequest(item);
      const again = ["GET", "HEAD"].includes(item.method) && "Don't ask again for GET to " + item.host;
      return { title: "Send this request to " + origin + "?", text: shown, button: "Send", again };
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
      }
      entry.answering = false;
      drawCard(entry);
    }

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
        entry.node.replaceChildren(...(line ? [make("span", "", line)] : []));
        return;
      }
      const card = item.kind === "allow"
        ? { title: item.title, text: item.detail.trimEnd(), button: item.button, again: item.again && "Don't ask again about " + item.again }
        : askCard(item);
      const drawn = JSON.stringify([card, entry.answering]);
      if (entry.drawn === drawn) return;
      entry.drawn = drawn;
      entry.node.className = "agent-card";
      const parts = [make("div", "agent-card-title", card.title)];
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
        button("agent-send-request", card.button, () => answer(entry, entry.always ? "send_and_stop_asking" : "send")),
        ...(item.tab_id ? [button("", "Edit", () => app.openTab(item.tab_id))] : []),
        button("", "Skip", () => answer(entry, "skip")),
      ];
      for (const node of actions) node.disabled = !!entry.answering;
      parts.push(make("div", "agent-card-actions", actions));
      entry.node.replaceChildren(...parts);
    }

    function copyButton(text) {
      const copy = button("agent-copy", "", async () => {
        try {
          await app.copy(text);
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
    // Below the answer a turn ended with: the text as the agent wrote it, and
    // how long the person waited for it.
    const doneLine = (item) => make("div", "agent-done", [copyButton(item.text), make("span", "", duration(item.took))]);
    const answers = {
      number: (part) => button("agent-number", part, () => app.openNumber(Number(part.slice(1))).catch(app.fail)),
      code: (text) => make("div", "agent-code", [make("pre", "", text), copyButton(text)]),
    };

    function draw(entry) {
      const { item, node } = entry;
      if (["ask", "allow"].includes(item.kind)) return drawCard(entry);
      node.className = "agent-" + item.kind;
      if (item.kind === "agent") {
        node.replaceChildren(...prose(item.text, make, answers), ...(item.took === undefined ? [] : [doneLine(item)]));
      } else if (item.kind === "step" && (item.record_id || item.tab_id || item.screen)) {
        node.replaceChildren(button("agent-link", item.text, () => goTo(item)));
      } else {
        node.replaceChildren(...(item.about ? [make("span", "agent-about", item.about)] : []), make("span", "", item.text));
      }
    }

    function goTo(step) {
      if (step.record_id) app.openRecord(step.record_id);
      else if (step.tab_id) app.openTab(step.tab_id);
      else app.openScreen(step.screen, step.item_id);
    }

    // Whether the last turn put a request on the wire.
    function hasSent() {
      // Not findLastIndex: the first WebKit of macOS 12 is without it.
      let sent = false;
      for (const { item } of items.values()) {
        if (item.kind === "you") sent = false;
        else if (item.kind === "step" && item.record_id && item.tab_id) sent = true;
      }
      return sent;
    }

    // Everything around what was said.
    function render() {
      const waiting = waits();
      working.classList.toggle("hidden", !busy || waiting);
      next.classList.toggle("hidden", busy || !hasSent());
      $("agentEmpty").classList.toggle("hidden", items.size > 0);
      $("agentMore").classList.toggle("hidden", !items.size);
      log.setAttribute("aria-busy", String(busy));
      $("agentMode").textContent = MODES.find(([key]) => key === mode)[1];
      const send = $("agentSend");
      send.classList.toggle("is-stop", busy);
      send.title = busy ? "Stop" : "Send";
      send.setAttribute("aria-label", send.title);
      toggle.classList.toggle("is-waiting", waiting && !isOpen());
      toggle.title = waiting && !isOpen() ? "Agent: waiting for you" : "Agent";
      toggle.setAttribute("aria-label", toggle.title);
      toggle.setAttribute("aria-expanded", String(isOpen()));
      const words = held.get(session)?.words;
      $("agentHeld").classList.toggle("hidden", !words);
      $("agentHeldLabel").textContent = words ? "Next: " + words : "";
      renderChoice();
    }

    function clear() {
      for (const { node } of items.values()) node.remove();
      items.clear();
    }

    // What the event stream brings: all of a conversation first, then what changed.
    function apply(changes) {
      const follow = atEnd();
      const live = changes.conversation === conversation;
      if (!live) clear();
      ({ conversation, mode, working: busy, choice = null } = changes);
      const done = changes.items.filter((item) => live && item.kind === "step" && !items.has(item.id));
      for (const item of changes.items) {
        let entry = items.get(item.id);
        if (!entry) {
          entry = { node: make("div") };
          items.set(item.id, entry);
          log.insertBefore(entry.node, working);
          if (live) app.slideIn(entry.node, "0, 8px");
        }
        entry.item = item;
        draw(entry);
      }
      render();
      if (follow) toEnd();
      // Only what it does now: what it did before moves nothing.
      for (const step of done) {
        if (step.show) goTo(step);
        else if (step.screen) app.changed(step.screen);
      }
      if (!busy) sendHeld();
    }
    const atEnd = () => log.scrollHeight - log.scrollTop - log.clientHeight < 48;
    const toEnd = () => { log.scrollTop = log.scrollHeight; };

    // The session on screen. What was typed for another one stays with it.
    function show(id) {
      if (id === session) return;
      drafts.set(session, text.value);
      text.value = drafts.get(id) || "";
      session = id;
      conversation = choice = null;
      mode = "ask";
      busy = false;
      clear();
      fit();
      render();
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
      about.classList.toggle("hidden", !pointed);
      $("agentAboutLabel").textContent = pointed?.label || "";
    }

    // The field takes its height from the conversation, whose end stays in view.
    function fit() {
      const follow = atEnd();
      text.style.height = "auto";
      text.style.height = Math.min(text.scrollHeight, 160) + "px";
      if (follow) toEnd();
    }

    // What was written while the agent worked, one message whatever number of
    // times Enter was pressed.
    function hold(words) {
      const before = held.get(session);
      held.set(session, { words: before ? before.words + "\n\n" + words : words, at: pointed || before?.at });
      text.value = "";
      fit();
      render();
    }

    function sendHeld(owner = session) {
      const { words, at } = held.get(owner) || {};
      if (!words || sending) return;
      held.delete(owner);
      render();
      say(words, at, owner).then((sent) => {
        if (sent) return;
        if (owner === session) takeBack(words);
        else drafts.set(owner, [words, drafts.get(owner)].filter(Boolean).join("\n\n"));
      });
    }

    // Back into the field, before what is there.
    function takeBack(words = held.get(session)?.words) {
      if (!words) return;
      held.delete(session);
      text.value = [words, text.value].filter(Boolean).join("\n\n");
      fit();
      render();
    }

    // The person wants it to do nothing more, so what is held does not go either.
    function stop() {
      takeBack();
      tell("stop");
    }

    // Whether the agent has it.
    async function say(words, at = pointed, owner = session) {
      if (!words.trim() || sending || !owner) return false;
      if (busy && owner === session) { hold(words); return true; }
      let sent = false;
      sending = true;
      try {
        // The agent reads the tab as it was saved.
        if (at?.tab && owner === session) await app.save();
        await post(owner, "message", {
          text: words,
          about: at ? { label: at.label, request: at.request, tab: at.tab } : undefined,
        });
        if (owner === session) {
          if (text.value === words) { text.value = ""; fit(); }
          toEnd();
        } else if (drafts.get(owner) === words) drafts.delete(owner);
        sent = true;
      } catch (error) {
        app.fail(error);
      }
      sending = false;
      return sent;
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
        label: "The agent may",
        rows: MODES.map(([key, label]) => ({ label, on: key === mode, pick: () => tell("settings", { mode: key }) })),
      };
      if (!chosenAgent()?.helpers) return [may];
      const row = (label, helpers) => ({
        label, on: helpers === !!chosen().helpers, pick: () => choose({ ...chosen(), agent: chosenAgent().id, helpers }),
      });
      return [may, { label: "Subagents", rows: [row("Off", false), row("On", true)] }];
    }
    const moreMenu = () => [{ rows: [{ label: "New conversation", pick: () => { takeBack(); tell("new"); } }] }];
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
      if (busy) stop();
      else say(text.value);
      toggle: () => open(!isOpen()),
    });
    $("agentHeldRemove").addEventListener("click", () => {
      takeBack();
      text.focus();
    });
    text.addEventListener("input", fit);
    text.addEventListener("keydown", (event) => {
      // An Enter that ends a composition belongs to it, and WebKit reports it
      // after the composition is over, as key code 229.
      if (event.isComposing || event.keyCode === 229) return;
      if (event.key === "Escape" && busy) stop();
      if (event.key !== "Enter" || event.shiftKey) return;
      event.preventDefault();
      say(text.value);
    });
    next.append(...NEXT.map((words) => button("", words, () => say(words))));
    // A selection changes by a click or a key, wherever it is made; this runs
    // after what they do.
    for (const kind of ["click", "keyup"]) {
      document.addEventListener(kind, () => { if (isOpen()) root.setTimeout(point, 0); });
    }

    return {
      apply,
      show,
      start: () => read().catch(() => {}),
      isWorking: () => busy,
      // The sessions whose agent is not at work. The one on screen says so itself.
      rested(ids) {
        for (const id of ids) if (id !== session) sendHeld(id);
      },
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
      },
    };
  }

  const api = { createController, prose };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperAgent = api;
})(typeof window === "undefined" ? globalThis : window);
