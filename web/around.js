// Try ways around: the dialog for one refused request, which goes out again in
// other ways of writing it. The server sends them and judges
// (src/access/around.rs).
(function (root) {
  "use strict";

  const fits = (row) => ["GET", "HEAD"].includes(row?.method) && [401, 403].includes(row.status);
  const refusalLine = ({ method, path, status }) => `${method} ${path} answers ${status}.`;
  const sendsLine = ({ planned, sign_in: name }) => `At most ${planned} requests, one after the other${name ? `, as ${name}` : ""}.`;

  // "//admin/users · 200 · 14 KB", for a way that got through.
  const wayLine = ({ way, status, response_bytes: bytes, same_as: same }, formatSize) => (
    [way, status, formatSize(bytes), same && `Same as #${same}`].filter(Boolean).join(" · "));

  const through = ({ answers }) => (answers || []).filter(({ came }) => came === "same_as" || came === "got_through");

  // What a finding of it says, for the person to change.
  function finding(result, formatSize) {
    const { host, method, number, path, status } = result;
    return {
      title: `${method} ${host}${path.split("?")[0]} answers past its ${status}`,
      severity: "high",
      note: [
        `#${number} is refused with ${status}. The same account gets an answer by:`,
        ...through(result).map((it) => `${wayLine(it, formatSize)} (#${it.number})`),
      ].join("\n"),
    };
  }

  // What the dialog shows below the words of a result: a line for each request
  // that is worth a look, and what to do next.
  const AROUND = {
    title: "Try ways around", start: "Try", path: "/api/access/around", line: refusalLine,
    lines: (result, app) => through(result).map((it) => [wayLine(it, app.formatSize), it.request]),
    next: (result, app) => through(result).slice(0, 1).map((it) => (
      ["Add finding…", () => app.askForFinding(it.request, finding(result, app.formatSize))])),
  };

  // For the request with this id. Try as another site is the same dialog. `choice` is
  // what the person can say of a check before, and what it is called in the request.
  function open(app, id, kind = AROUND) {
    const session = app.sessionId();
    const { backdrop, form, body, footer, element, button, warning } = root.SniperAtOnce.frame(app.document, kind.title);
    const what = element("p", "recon-help at-once-what"), says = element("p", "recon-help"), ways = element("div", "at-once-answers around-ways");
    says.setAttribute("role", "status");
    ways.hidden = true;
    const box = element("input");
    box.type = "checkbox";
    body.append(what, says, ways);
    const send = button("primary-action", kind.start), cancel = button("secondary-action", "Cancel", () => (run ? run.stop() : close()));
    send.type = "submit";
    send.disabled = true;
    footer.append(cancel, send);
    let plan = null, run = null;
    const going = new AbortController();
    const dismiss = app.openDialog(backdrop, () => going.abort());
    const close = () => dismiss();

    function say(line, warns = false) {
      says.textContent = line;
      says.classList.toggle("recon-warning", warns);
    }

    // The answer, or nothing when it is said why there is none.
    async function ask(preview) {
      try {
        const { path } = kind, body = { session_id: session, request: id, ...(box.checked ? kind.choice.asks : {}), preview };
        if (!preview) run = root.SniperAtOnce.ask(app, { path, body, signal: going.signal, says, planned: plan.planned });
        const response = await (run?.answer ?? app.request(path, {
          method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body), signal: going.signal,
        }));
        if (!response.ok) throw new Error(await response.text() || "Sniper did not send it. Try again.");
        return await response.json();
      } catch (error) {
        if (!going.signal.aborted) say(error.message, true);
        return null;
      }
    }

    function draw(result) {
      const found = kind.lines(result, app);
      say(result.says);
      ways.replaceChildren(...found.map(([line, request]) => {
        const node = button(kind.sentences ? "secondary-action is-sentence" : "secondary-action", line, () => {
          close();
          app.openRow(request);
        });
        node.title = "Open in HTTP";
        return node;
      }));
      ways.hidden = !found.length;
      footer.append(...kind.next(result, app).map(([label, run]) => button("primary-action", label, () => {
        close();
        run();
      })));
    }

    // What goes out is said before it does, also when the person chooses once more.
    async function count() {
      send.disabled = true;
      const { checked } = box, counted = await ask(true);
      if (!counted || box.checked !== checked) return;
      plan = counted;
      what.textContent = kind.line(plan);
      say((kind.sends || sendsLine)(plan));
      if (kind.changes?.(plan)) says.append(warning());
      send.disabled = false;
    }

    box.addEventListener("change", () => {
      send.className = "primary-action";
      send.textContent = kind.start;
      ways.hidden = true;
      footer.replaceChildren(cancel, send);
      return count();
    });
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (send.disabled) return;
      send.disabled = box.disabled = true;
      send.className = "primary-action";
      send.textContent = kind.start;
      ways.hidden = true;
      footer.replaceChildren(cancel, send);
      cancel.textContent = "Stop";
      // What had the focus is off until the end.
      cancel.focus();
      const result = await ask(false);
      run = null;
      if (going.signal.aborted) return;
      cancel.textContent = "Close";
      send.disabled = box.disabled = false;
      send.className = "secondary-action run-again";
      send.textContent = `${kind.start} again`;
      footer.replaceChildren(send, cancel);
      cancel.focus();
      if (result) draw(result);
    });
    cancel.focus();
    return count().then(() => {
      if (!plan) return;
      const label = kind.choice?.label(plan);
      if (label) {
        const choice = element("label", "recon-check");
        choice.append(box, element("span", "", label));
        body.replaceChildren(what, choice, says, ways);
      }
      send.focus();
    });
  }

  const api = { finding, fits, open, refusalLine, sendsLine, wayLine };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperAround = api;
})(typeof window !== "undefined" ? window : globalThis);
