// Try ways around: the dialog for one refused request, which goes out again in
// other ways of writing it. The server sends them and judges
// (src/access/around.rs).
(function (root) {
  "use strict";

  const fits = (row) => ["GET", "HEAD"].includes(row?.method) && [401, 403].includes(row.status);
  const refusalLine = ({ method, path, status }) => `${method} ${path} answers ${status}.`;
  const sendsLine = ({ planned }) => `At most ${planned} requests, one after the other.`;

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

  // For the refused request with this id.
  function open(app, id) {
    const session = app.sessionId();
    const { backdrop, form, body, footer, element, button } = root.SniperAtOnce.frame(app.document, "Try ways around");
    const what = element("p", "recon-help at-once-what"), says = element("p", "recon-help"), ways = element("div", "at-once-answers around-ways");
    says.setAttribute("role", "status");
    ways.hidden = true;
    body.append(what, says, ways);
    const send = button("primary-action", "Try"), cancel = button("secondary-action", "Cancel", () => (run ? run.stop() : close()));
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
        const path = "/api/access/around", body = { session_id: session, request: id, preview };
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
      const found = through(result);
      say(result.says);
      ways.replaceChildren(...found.map((it) => {
        const node = button("secondary-action", wayLine(it, app.formatSize), () => {
          close();
          app.openRow(it.request);
        });
        node.title = "Open in HTTP";
        return node;
      }));
      ways.hidden = !found.length;
      if (!found.length) return;
      footer.append(button("primary-action", "Add finding…", () => {
        close();
        app.askForFinding(found[0].request, finding(result, app.formatSize));
      }));
    }

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (send.disabled) return;
      send.disabled = true;
      send.className = "primary-action";
      send.textContent = "Try";
      ways.hidden = true;
      footer.replaceChildren(cancel, send);
      cancel.textContent = "Stop";
      const result = await ask(false);
      run = null;
      if (going.signal.aborted) return;
      cancel.textContent = "Close";
      send.disabled = false;
      send.className = "secondary-action run-again";
      send.textContent = "Try again";
      footer.replaceChildren(send, cancel);
      cancel.focus();
      if (result) draw(result);
    });
    cancel.focus();
    return ask(true).then((counted) => {
      if (!counted) return;
      plan = counted;
      what.textContent = refusalLine(plan);
      say(sendsLine(plan));
      send.disabled = false;
      send.focus();
    });
  }

  const api = { finding, fits, open, refusalLine, sendsLine, wayLine };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperAround = api;
})(typeof window !== "undefined" ? window : globalThis);
