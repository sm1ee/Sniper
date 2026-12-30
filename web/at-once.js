// Send at once: the dialog of Replay for one request many times, or the tabs of
// a group once each, that go out at the same moment, and what came back. The
// server sends them (src/at_once.rs), and with "Look at" says what a GET shows
// before and after them (src/access/change/at_once.rs).
(function (root) {
  "use strict";
  // Two looks before the requests and one after them.
  const FIRST = 20, MOST = 50, LOOKS = 3;
  const STOPPING = "Stopping…";

  const list = (words) => words.join(" and ");

  // What went, by which way, and why the rest did not go with it.
  function resultLine({ asked, together, answered_early: early, over, server_takes: takes, not_sent: left, stopped }) {
    if (stopped && !together && !early) return "Not sent: it was stopped.";
    if (!over.length) return left ? `The first request did not get through, so the other ${left} were not sent.` : "Nothing was sent.";
    const all = together === asked ? `${asked}` : `${together} of ${asked}`;
    return [
      `${all} sent at the same moment over ${list(over)}.`,
      takes && `The server takes ${takes} at a time.`,
      left && `${left} ${left === 1 ? "was" : "were"} not sent.`,
      early && `${early} ${early === 1 ? "was" : "were"} answered before the end of the request went.`,
      stopped && `It was stopped before ${stopped} ${stopped === 1 ? "was" : "were"} answered.`,
    ].filter(Boolean).join(" ");
  }

  const answerLabel = ({ count, status }) => `${count} × ${status ?? "no answer"}`;
  const lookLabel = ({ number, path, operation, owner }) => [`#${number} ${operation || path}`, owner].filter(Boolean).join(" · ");

  // What a finding of it is about and says, for the person to change: how often is
  // right is theirs to know. Nothing where no request was answered.
  function finding(result, { requests, summary }) {
    const { says, answers = [], asked, not_sent: left = 0, look } = result, sent = asked - left;
    const came = answers.filter(({ status, transaction_ids: rows }) => status && rows.length);
    const kind = came.find(({ status }) => status >= 200 && status < 300) || came[0];
    if (!kind) return null;
    const paths = new Set(requests.map(({ request }) => `${request.method} ${request.path.split("?")[0]}`));
    const looks = (look?.sent || []).filter((row) => row.number).map((row) => `#${row.number}`);
    return [kind.transaction_ids[0], {
      title: `${requests.length === 1 ? `${summary} sent ${sent} times` : `${sent} requests`} at the same moment: ${kind.count} ${kind.count === 1 ? "gets" : "get"} ${kind.status}`,
      note: [
        requests.length > 1 && `Requests: ${[...paths].join(", ")}.`, says, resultLine(result),
        !says && `Answers: ${answers.map(answerLabel).join(", ")}.`, looks.length && `Looks: ${looks.join(", ")}.`,
      ].filter(Boolean).join("\n"),
    }];
  }

  // An empty dialog of Replay, and what its parts are made with.
  function frame(document, title) {
    const element = (tag, className, text) => {
      const node = document.createElement(tag);
      if (className) node.className = className;
      if (text !== undefined) node.textContent = text;
      return node;
    };
    const button = (className, text, press) => {
      const node = element("button", className, text);
      node.type = "button";
      if (press) node.addEventListener("click", press);
      return node;
    };
    const backdrop = element("div", "modal-backdrop"), form = element("form", "modal-card access-form");
    form.setAttribute("role", "dialog");
    form.setAttribute("aria-modal", "true");
    form.setAttribute("aria-label", title);
    form.noValidate = true;
    const header = element("header", "modal-header"), body = element("div", "modal-body"), footer = element("footer", "modal-footer");
    header.append(element("h2", "", title));
    form.append(header, body, footer);
    backdrop.append(form);
    // It has the focus after a click on what can have none, so that it hears Escape.
    backdrop.tabIndex = -1;
    // A run ends by Stop: a stray click closed the window and lost what it had found.
    backdrop.addEventListener("click", (event) => {
      if (event.target === backdrop && body.querySelector('[aria-busy="true"]')) event.stopImmediatePropagation();
    });
    // The first Escape is its Stop too, and the next one closes.
    backdrop.addEventListener("keydown", (event) => {
      const runs = body.querySelector('[aria-busy="true"]');
      if (event.key !== "Escape" || event.isComposing || event.defaultPrevented || !runs || runs.textContent === STOPPING) return;
      event.preventDefault();
      [...footer.children].find((it) => it.textContent === "Stop").click();
    });
    // Follows the number of requests in the windows whose requests can write.
    const warning = () => element("span", "recon-warning", " This can change data.");
    return { backdrop, form, body, footer, element, button, warning };
  }

  // Posts a check that the server answers at its end (`wait_for` in
  // src/access.rs). Until then the line `says` tells how far it is, by an id that
  // is of this run alone, and `stop` has it answer with what it found by then.
  function ask(app, { path, body, signal, says, planned }) {
    const id = app.newId();
    let timer = null, isOver = false, method = "GET";
    says.classList.toggle("recon-warning", false);
    says.textContent = `0 of at most ${planned} requests`;
    // Or a screen reader reads out each number.
    says.setAttribute("aria-busy", "true");
    async function look() {
      const asked = method;
      try {
        const response = await app.request(`/api/access/runs/${id}`, { method: asked, signal });
        const { sent, waits } = response.ok ? await response.json() : {};
        if (response.ok && !isOver && method === "GET") says.textContent = waits ? "Waiting for callbacks" : `${sent} of at most ${planned} requests`;
      } catch { /* The check itself says what is wrong. */ }
      follow();
    }
    function follow() {
      clearTimeout(timer);
      if (!isOver) timer = setTimeout(look, 500);
    }
    const answer = app.request(path, {
      method: "POST", headers: { "content-type": "application/json", "x-sniper-run": id }, body: JSON.stringify(body), signal,
    }).finally(() => {
      isOver = true;
      clearTimeout(timer);
      says.setAttribute("aria-busy", "false");
    });
    follow();
    // Said again until the answer comes: the server may not know the run yet.
    const stop = () => {
      method = "POST";
      says.textContent = STOPPING;
      look();
    };
    return { answer, stop };
  }

  // `requests` is what goes out, as /api/replay/at-once takes it, and
  // `summary` is what the dialog says of it. One request has a number of times.
  function open(app, { requests, summary }) {
    const session = app.sessionId();
    const { backdrop, form, body, footer, element, button } = frame(app.document, "Send at once");
    const field = element("label", "settings-field"), times = element("input");
    times.type = "number";
    times.min = 2;
    times.max = MOST;
    times.value = FIRST;
    field.append(element("span", "", "Requests"), times);
    const lookField = element("label", "settings-field"), look = element("select");
    lookField.append(element("span", "", "Look at"), look);
    lookField.hidden = true;
    const says = element("p", "recon-help at-once-says"), answers = element("div", "at-once-answers");
    says.setAttribute("role", "status");
    body.append(element("p", "recon-help at-once-what", summary), ...(requests.length === 1 ? [field] : []), lookField, says, answers);
    const send = button("primary-action", "Send"), cancel = button("secondary-action", "Cancel", () => (run ? run.stop() : close()));
    send.type = "submit";
    footer.append(cancel, send);

    let sending = null, run = null;
    const opened = new AbortController();
    const dismiss = app.openDialog(backdrop, () => {
      opened.abort();
      sending?.abort();
    });
    const close = () => dismiss();

    const count = () => (requests.length === 1 ? Number(times.value) : requests.length);
    // Before the first press: what a look adds to the requests.
    function ready() {
      draw({ line: look.value && count() ? `At most ${count() + LOOKS} requests.` : "" });
    }

    // What can be looked at, the first of which fits by its address. The window
    // sends without one too, so it says nothing of an answer that does not come.
    async function offerLooks() {
      const option = (value, text) => Object.assign(element("option", "", text), { value });
      try {
        const response = await app.request("/api/access/at-once", {
          method: "POST", headers: { "content-type": "application/json" }, signal: opened.signal,
          body: JSON.stringify({ session_id: session, requests, copies: requests.length === 1 ? FIRST : 1, preview: true }),
        });
        const { looks, others } = await response.json();
        if (!looks.length && !others.length || sending) return;
        look.replaceChildren(option("", "None"), ...[...looks, ...others].map((it) => option(it.request, lookLabel(it))));
        look.value = looks[0]?.request ?? "";
        lookField.hidden = false;
        ready();
      } catch { /* Then there is none to choose. */ }
    }

    function draw({ line = "", warns = false, kinds = [], looks = [] } = {}) {
      times.disabled = look.disabled = send.disabled = !!sending;
      says.textContent = line;
      says.classList.toggle("recon-warning", warns);
      answers.replaceChildren(...kinds.map((kind) => {
        const [first] = kind.transaction_ids;
        const node = button("secondary-action", answerLabel(kind), () => {
          close();
          app.openRow(first);
        });
        node.disabled = !first;
        node.title = kind.error || "Open one in HTTP";
        return node;
      }), ...looks.map((row, index) => {
        const node = button("secondary-action", `Look ${index + 1} · ${row.status ?? "no answer"}`, () => {
          close();
          app.openRow(row.request);
        });
        node.disabled = !row.request;
        node.title = row.why || "Open in HTTP";
        return node;
      }));
    }

    times.addEventListener("input", ready);
    look.addEventListener("change", ready);

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (sending) return;
      const copies = requests.length === 1 ? Number(times.value) : 1;
      if (requests.length === 1 && !(Number.isInteger(copies) && copies >= 2 && copies <= MOST)) {
        draw({ line: `Give a number from 2 to ${MOST}.`, warns: true });
        times.focus();
        return;
      }
      const mine = sending = new AbortController(), from = app.document.activeElement;
      cancel.textContent = "Stop";
      footer.replaceChildren(cancel, send);
      // What had the focus is off until the end.
      cancel.focus();
      draw();
      const body = { session_id: session, requests, copies, ...(look.value && { look: look.value }) };
      const path = look.value ? "/api/access/at-once" : "/api/replay/at-once";
      run = ask(app, { path, body, signal: mine.signal, says, planned: count() + (look.value ? LOOKS : 0) });
      let shown, found;
      try {
        const response = await run.answer;
        if (!response.ok) throw new Error(await response.text() || "Sniper did not send them. Try again.");
        const result = await response.json();
        const { says: seen, over, answers: kinds = [], look: looked } = result;
        shown = {
          line: [seen, over && resultLine(result)].filter(Boolean).join(" "),
          warns: looked?.verdict === "not_sent", kinds, looks: looked?.sent,
        };
        found = finding(result, { requests, summary });
      } catch (error) {
        shown = { line: error.message, warns: true };
      }
      if (mine.signal.aborted) return;
      sending = run = null;
      draw(shown);
      cancel.textContent = "Close";
      // On their left, or Send would stand where Stop was.
      if (found) footer.replaceChildren(button("secondary-action", "Add finding…", () => {
        close();
        app.askForFinding(...found);
      }), cancel, send);
      // Off while it went, the number or Send lost the focus.
      from?.focus();
    });
    draw();
    (requests.length === 1 ? times : send).focus();
    if (requests.length === 1) times.select();
    return offerLooks();
  }

  const api = { MOST, answerLabel, ask, finding, frame, lookLabel, open, resultLine };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperAtOnce = api;
})(typeof window !== "undefined" ? window : globalThis);
