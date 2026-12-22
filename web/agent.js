(function (root) {
  "use strict";
  const MODES = [["look", "Look only"], ["ask", "Ask before sending"], ["scope", "Send in Scope"]];
  const EFFORTS = { xhigh: "Extra high" };
  // Offered after a turn that sent something.
  const NEXT = ["Write up as finding", "Check other endpoints"];
  // Characters of a request in its card; the Replay tab has the rest.
  const CARD_TEXT = 6000;

  const effortLabel = (level) => EFFORTS[level] || level.charAt(0).toUpperCase() + level.slice(1);

  // The agent's words as nodes. They can repeat captured traffic, so nothing
  // in them becomes markup, and a link or a picture stays text: following one
  // would tell its host what was read here.
  function inline(text, make) {
    return text.split(/(`[^`\n]+`|\*\*(?:[^*]|\*(?!\*))+\*\*)/).filter(Boolean).map((part) => {
      if (/^`[^`]+`$/.test(part)) return make("code", "", part.slice(1, -1));
      if (/^\*\*[^]+\*\*$/.test(part)) return make("strong", "", inline(part.slice(2, -2), make));
      return make("span", "", part);
    });
  }

  function prose(text, make) {
    const lines = text.split("\n"), blocks = [];
    const cells = (line) => line.trim().replace(/^\||\|$/g, "").split("|").map((cell) => cell.trim());
    let list = null, words = [];
    const endParagraph = () => {
      if (words.length) blocks.push(make("p", "", inline(words.join("\n"), make)));
      words = [];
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
        list.node.append(make("li", nested ? "is-nested" : "", inline(item[3], make)));
        continue;
      }
      // Blank lines are between the items of one list too.
      if (!line.trim()) { endParagraph(); continue; }
      list = null;
      if (/^\s*```/.test(line)) {
        endParagraph();
        const code = [];
        for (at += 1; at < lines.length && !/^\s*```/.test(lines[at]); at += 1) code.push(lines[at]);
        blocks.push(make("pre", "", code.join("\n")));
      } else if (/^\s*\|/.test(line) && /^\s*\|?[\s:|-]*-[\s:|-]*$/.test(lines[at + 1] || "")) {
        endParagraph();
        const row = (tag, source) => make("tr", "", cells(source).map((cell) => make(tag, "", inline(cell, make))));
        const rows = [row("th", line)];
        for (at += 2; at < lines.length && /^\s*\|/.test(lines[at]); at += 1) rows.push(row("td", lines[at]));
        at -= 1;
        blocks.push(make("div", "agent-table", [make("table", "", rows)]));
      } else if (/^\s*(?:-{3,}|\*{3,})\s*$/.test(line)) {
        endParagraph();
      } else if (/^#{1,6}\s/.test(line)) {
        endParagraph();
        blocks.push(make("p", "agent-heading", inline(line.replace(/^#+\s+/, ""), make)));
      } else {
        words.push(line);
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
    const waits = () => [...items.values()].some(({ item }) => item.kind === "ask" && item.state === "waiting");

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

    async function answer(entry, reply) {
      const owner = session;
      // What is on the card now, and not what the save below may bring.
      const shown = reply === "skip" ? undefined : app.tab(entry.item.tab_id)?.shown;
      entry.answering = true;
      drawCard(entry);
      try {
        if (reply !== "skip") await app.save(entry.item.tab_id);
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
        const what = item.method + " " + item.url;
        // The line for the answer follows a request that was sent.
        const line = { skipped: "Skipped " + what, ended: "Not sent: " + what }[item.state];
        entry.node.className = line ? "agent-step" : "hidden";
        entry.node.replaceChildren(...(line ? [make("span", "", line)] : []));
        return;
      }
      const { origin, text: shown } = cardRequest(item);
      const drawn = JSON.stringify([origin, shown, entry.answering]);
      if (entry.drawn === drawn) return;
      entry.drawn = drawn;
      entry.node.className = "agent-card";
      const parts = [make("div", "agent-card-title", "Send this request to " + origin + "?"), make("pre", "", shown)];
      if (["GET", "HEAD"].includes(item.method)) {
        const box = make("input", "switch-input");
        box.type = "checkbox";
        box.setAttribute("role", "switch");
        box.checked = !!entry.always;
        box.addEventListener("change", () => { entry.always = box.checked; });
        parts.push(make("label", "agent-card-always", [make("span", "", "Don't ask again for GET to " + item.host), box]));
      }
      const send = button("agent-send-request", "Send", () => answer(entry, entry.always ? "send_and_stop_asking" : "send"));
      const edit = button("", "Edit", () => app.openTab(item.tab_id));
      const skip = button("", "Skip", () => answer(entry, "skip"));
      for (const node of [send, edit, skip]) node.disabled = !!entry.answering;
      parts.push(make("div", "agent-card-actions", [send, edit, skip]));
      entry.node.replaceChildren(...parts);
    }

    function draw(entry) {
      const { item, node } = entry;
      if (item.kind === "ask") return drawCard(entry);
      node.className = "agent-" + item.kind;
      if (item.kind === "agent") {
        node.replaceChildren(...prose(item.text, make));
      } else if (item.kind === "step" && (item.record_id || item.tab_id)) {
        node.replaceChildren(button("agent-link", item.text, () => (
          item.record_id ? app.openRecord(item.record_id) : app.openTab(item.tab_id))));
      } else {
        node.replaceChildren(...(item.about ? [make("span", "agent-about", item.about)] : []), make("span", "", item.text));
      }
    }

    // Whether the last turn put a request on the wire.
    function hasSent() {
      const kinds = [...items.values()].map(({ item }) => item);
      return kinds.slice(kinds.findLastIndex((item) => item.kind === "you") + 1)
        .some((item) => item.kind === "step" && item.record_id && item.tab_id);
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
      toggle.title = waiting && !isOpen() ? "Agent: a request waits for you" : "Agent";
      toggle.setAttribute("aria-label", toggle.title);
      toggle.setAttribute("aria-expanded", String(isOpen()));
      renderChoice();
    }

    function clear() {
      for (const { node } of items.values()) node.remove();
      items.clear();
    }

    // What the event stream brings: all of a conversation first, then what changed.
    function apply(changes) {
      const follow = log.scrollHeight - log.scrollTop - log.clientHeight < 48;
      if (changes.conversation !== conversation) clear();
      ({ conversation, mode, working: busy, choice = null } = changes);
      for (const item of changes.items) {
        let entry = items.get(item.id);
        if (!entry) {
          entry = { node: make("div") };
          items.set(item.id, entry);
          log.insertBefore(entry.node, working);
        }
        entry.item = item;
        draw(entry);
      }
      render();
      if (follow) toEnd();
    }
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
      try {
        choice = await (await post(session, "choice", next)).json();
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

    // Asks which programs there are; `models` starts them to read their lists.
    function read(models) {
      reading = app.request("/api/agent" + (models ? "?models=true" : "")).then(async (response) => {
        if (!response.ok) throw new Error("The agents could not be read.");
        const found = await response.json();
        agents = found.agents;
        last = found.choice || null;
        toggle.classList.toggle("hidden", !agents.length);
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

    function fit() {
      text.style.height = "auto";
      text.style.height = Math.min(text.scrollHeight, 160) + "px";
    }

    async function say(words) {
      if (!words.trim() || busy || sending || !session) return;
      const owner = session, at = pointed;
      sending = true;
      try {
        // The agent reads the tab as it was saved.
        if (at?.tab) await app.save();
        await post(owner, "message", {
          text: words,
          about: at ? { label: at.label, request: at.request, tab: at.tab } : undefined,
        });
        if (owner !== session) drafts.delete(owner);
        else if (text.value === words) { text.value = ""; fit(); }
        toEnd();
      } catch (error) {
        app.fail(error);
      }
      sending = false;
    }

    function open(shown) {
      panel.classList.toggle("hidden", !shown);
      render();
      if (!shown) return;
      read(true).catch(app.fail);
      point();
      toEnd();
      fit();
      text.focus();
    }

    toggle.addEventListener("click", () => open(!isOpen()));
    const modeMenu = () => [{
      label: "The agent may",
      rows: MODES.map(([key, label]) => ({ label, on: key === mode, pick: () => tell("settings", { mode: key }) })),
    }];
    const moreMenu = () => [{ rows: [{ label: "New conversation", pick: () => tell("new") }] }];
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
      app.pick($("agentModel"), pickerPrograms());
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
      if (busy) tell("stop");
      else say(text.value);
    });
    text.addEventListener("input", fit);
    text.addEventListener("keydown", (event) => {
      // An Enter that ends a composition belongs to it, and WebKit reports it
      // after the composition is over, as key code 229.
      if (event.key !== "Enter" || event.shiftKey || event.isComposing || event.keyCode === 229) return;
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
      start: () => read(false).catch(() => {}),
      isWorking: () => busy,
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
