// Send at once: the dialog of Replay for one request many times, or the tabs of
// a group once each, that go out at the same moment, and what came back. The
// server sends them (src/at_once.rs).
(function (root) {
  "use strict";
  const FIRST = 20, MOST = 50;

  const list = (words) => words.join(" and ");

  // What went, by which way, and why the rest did not go with it.
  function resultLine({ asked, together, answered_early: early, over, server_takes: takes, not_sent: left }) {
    if (!over.length) return left ? `The first request did not get through, so the other ${left} were not sent.` : "Nothing was sent.";
    const all = together === asked ? `${asked}` : `${together} of ${asked}`;
    return [
      `${all} sent at the same moment over ${list(over)}.`,
      takes && `The server takes ${takes} at a time.`,
      left && `${left} ${left === 1 ? "was" : "were"} not sent.`,
      early && `${early} ${early === 1 ? "was" : "were"} answered before the end of the request went.`,
    ].filter(Boolean).join(" ");
  }

  const answerLabel = ({ count, status }) => `${count} × ${status ?? "no answer"}`;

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
      says.textContent = "Stopping…";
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
    const says = element("p", "recon-help at-once-says"), answers = element("div", "at-once-answers");
    says.setAttribute("role", "status");
    body.append(element("p", "recon-help at-once-what", summary), ...(requests.length === 1 ? [field] : []), says, answers);
    const send = button("primary-action", "Send"), cancel = button("secondary-action", "Cancel", () => close());
    send.type = "submit";
    footer.append(cancel, send);

    let sending = null;
    const dismiss = app.openDialog(backdrop, () => sending?.abort());
    const close = () => dismiss();

    function draw({ line = "", warns = false, kinds = [] } = {}) {
      times.disabled = send.disabled = !!sending;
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
      }));
    }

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
      draw({ line: "Sending…" });
      let shown;
      try {
        const response = await app.request("/api/replay/at-once", {
          method: "POST", headers: { "content-type": "application/json" },
          body: JSON.stringify({ session_id: session, requests, copies }), signal: mine.signal,
        });
        if (!response.ok) throw new Error(await response.text() || "Sniper did not send them. Try again.");
        const result = await response.json();
        shown = { line: resultLine(result), kinds: result.answers };
      } catch (error) {
        shown = { line: error.message, warns: true };
      }
      if (mine.signal.aborted) return;
      sending = null;
      draw(shown);
      cancel.textContent = "Close";
      // Off while it went, the number or Send lost the focus.
      from?.focus();
    });
    draw();
    (requests.length === 1 ? times : send).focus();
    if (requests.length === 1) times.select();
  }

  const api = { MOST, answerLabel, ask, frame, open, resultLine };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperAtOnce = api;
})(typeof window !== "undefined" ? window : globalThis);
