// Sign-ins that have a name: saving one from a row of History, putting one on
// the request in Replay, and the line over a response that looks signed out.
// The server has the values and says what a request carries. Here are names.
(function (root) {
  "use strict";
  const NOTHING_TO_SAVE = "This request has no cookie or sign-in header.";

  function ago(time, now) {
    const minutes = Math.floor((now - Date.parse(time)) / 60_000);
    if (minutes < 1) return "just now";
    if (minutes < 60) return `${minutes} min ago`;
    if (minutes < 24 * 60) return `${Math.floor(minutes / 60)} h ago`;
    const days = Math.floor(minutes / (24 * 60));
    return days === 1 ? "1 day ago" : `${days} days ago`;
  }

  function createController(app) {
    const [menu, divider, line, text, button, title] = ["Menu", "Divider", "Line", "Text", "Update", "Name"]
      .map((part) => app.document.getElementById("replaySignIn" + part));
    // By tab: the response `of` which the line is, the `name` and `host` that
    // look signed out, and what it `said` instead, of the request's `text`.
    const lines = new WeakMap();
    let drawn = 0, updating = false;
    // The tab whose sign-in is named beside the title, and the last question.
    let named = null, asked = 0;

    async function call(path, body) {
      const response = await app.request(path, body && {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(body),
      });
      if (!response.ok) throw new Error(await response.text() || "Sniper did not take that. Try again.");
      return response.json();
    }
    // For a press that has nothing more to do than to say what went wrong.
    const tell = (work, done) => work.then(() => done && app.tell(done)).catch(app.fail);
    const carriedBy = (id, session) =>
      call(`/api/transactions/${encodeURIComponent(id)}/sign-in?session_id=${encodeURIComponent(session)}`);

    // --- A row of History ---

    async function save(at, id, session) {
      try {
        const request = await carriedBy(id, session);
        if (!request.signs_in) throw new Error(NOTHING_TO_SAVE);
        const own = (await call("/api/sign-ins")).filter((it) => it.session_id === session);
        own.sort((a, b) => Date.parse(b.saved_at) - Date.parse(a.saved_at));
        app.askName(at, own[0]?.name || "", (name) =>
          tell(call("/api/sign-ins", { session_id: session, request: id, name }), `Saved ${name}`));
      } catch (error) {
        app.fail(error);
      }
    }

    // --- The request in Replay ---

    async function signIn(tab, name) {
      const before = tab.requestText;
      const changed = await call("/api/sign-ins/put", { ...app.draft(tab), name, text: before });
      // Typed meanwhile.
      if (tab.requestText !== before) return signIn(tab, name);
      // The response is still that of this request.
      if (changed.text === before) return;
      // Where the last values were from is not said of these.
      lines.delete(tab);
      app.setText(tab, changed.text);
      draw();
    }

    function item(label, press, mark) {
      const node = app.document.createElement("button");
      node.type = "button";
      node.className = "context-menu-item";
      node.textContent = label;
      if (mark) {
        const shown = app.document.createElement("span");
        shown.className = "context-menu-shortcut";
        shown.textContent = "✓";
        node.append(shown);
      }
      node.addEventListener("click", press);
      return node;
    }

    // Fills the part of the request's menu. The names come a moment later.
    async function drawMenu(tab, at) {
      const mine = ++drawn;
      // Hex has no undo, and what was typed before it could not come back.
      const hex = app.isHex();
      for (const part of [menu, divider]) part.classList.toggle("hidden", hex);
      if (hex) return menu.replaceChildren();
      const show = (names, carries, any) => {
        const label = app.document.createElement("span");
        label.className = "context-menu-label";
        label.textContent = "Sign in as";
        menu.replaceChildren(label,
          ...names.map((name) => item(name, () => tell(signIn(tab, name)), name === carries)),
          item("Signed out", () => tell(signIn(tab, null))),
          ...(any ? [item("Rename or remove…", () => tell(change(at)))] : []));
      };
      show([]);
      const [fits, all] = await Promise.allSettled([call("/api/sign-ins/for", app.draft(tab)), call("/api/sign-ins")]);
      if (mine !== drawn) return;
      // A request that has no host yet has no names.
      show(fits.value?.names || [], fits.value?.carries, all.value?.length);
    }

    async function change(at) {
      const all = await call("/api/sign-ins");
      app.menu(at, all.map(({ name }) => [name, (click) => {
        click.stopPropagation();
        app.menu(at, [
          [`Rename ${name}`, (again) => {
            again.stopPropagation();
            app.askName(at, name, (to) => tell(call("/api/sign-ins/rename", { from: name, to }).then(showName)));
          }],
          [`Remove ${name}`, () => tell(call("/api/sign-ins/remove", { name }).then(showName), `Removed ${name}`)],
        ]);
      }]));
    }

    // --- The line over the response ---

    function draw() {
      const tab = app.tab(), it = tab && lines.get(tab);
      const said = it?.said || (it?.name ? `${it.name} looks signed out` : "");
      text.textContent = said;
      button.classList.toggle("hidden", !it?.name);
      line.classList.toggle("hidden", !said);
    }

    // For each time the response is drawn or the request changes. A response is
    // asked about once.
    function sync() {
      const tab = app.tab(), response = tab?.responseRecord;
      showName();
      const it = tab && lines.get(tab);
      if (response && it?.of !== response.id) {
        const now = { of: response.id };
        lines.set(tab, now);
        carriedBy(response.id, app.session()).then(({ name, host, signed_out }) => {
          if (name && signed_out) Object.assign(now, { name, host });
          draw();
        }, () => {}); // The request is not in History any more.
      } else if (!response && it && it.text !== tab.requestText) {
        lines.delete(tab);
      }
      draw();
    }

    async function update() {
      const tab = app.tab(), it = tab && lines.get(tab);
      if (!it?.name || updating) return;
      updating = true;
      try {
        const { host } = it;
        const { carries, had } = await call("/api/sign-ins/for", app.draft(tab));
        // It can have another name by now, and another account the old one.
        const name = carries || had || it.name;
        // Another tab can have updated it already, and it carries none then.
        const now = carries ? await call("/api/sign-ins/update", { name, host })
          : (await call("/api/sign-ins")).find((other) => other.name === name);
        const from = now?.hosts.find((other) => other.host === host);
        await signIn(tab, name);
        const other = app.otherSession(now?.session_id);
        const number = from && `From #${from.request}${other ? ` in ${other}` : ""}`;
        lines.set(tab, { said: number && `${number}, ${ago(from.captured_at, app.now())}`, text: tab.requestText });
        // The button goes, and takes the focus with it.
        if (app.document.activeElement === button) app.focusRequest();
      } catch (error) {
        it.said = error.message;
      }
      updating = false;
      draw();
    }
    button.addEventListener("click", update);

    // The name that a request goes out as, also with values that were renewed since.
    async function nameFor(draft) {
      const { carries, had } = await call("/api/sign-ins/for", draft);
      return carries || had;
    }
    const nameOf = (tab) => nameFor(app.draft(tab));

    // The rows of a menu for a handshake. A WebSocket tab has headers and no text
    // of a request, so `change` gets those.
    async function handshakeRows(request, change) {
      const { names, carries } = await call("/api/sign-ins/for", { request });
      const pick = (name) => () => tell(
        call("/api/sign-ins/put", { request, name }).then((changed) => change(changed.request.headers)));
      return [...names.map((name) => ({ label: name, on: name === carries, pick: pick(name) })),
        { label: "Signed out", pick: pick(null) }];
    }

    // Typing asks once, when it pauses. Another tab is named at once.
    function showName() {
      const mine = ++asked, tab = app.tab(), isSame = tab === named;
      if (!isSame) title.textContent = "";
      named = tab;
      if (tab) setTimeout(async () => {
        if (mine !== asked) return;
        // A request that has no host yet has none.
        const name = await nameOf(tab).catch(() => null);
        if (mine === asked) title.textContent = name || "";
      }, isSame ? 300 : 0);
    }

    return { drawMenu, handshakeRows, nameFor, nameOf, save, signIn, sync };
  }

  const api = { ago, createController };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperSignIns = api;
})(typeof window !== "undefined" ? window : globalThis);
