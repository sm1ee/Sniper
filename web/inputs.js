// Check inputs: the dialog for one request, whose values each get a few signs
// that a sound server takes for text. The server sends them, judges and lists
// what it found (src/access/inputs.rs).
(function (root) {
  "use strict";

  // "GET /search: q, sort, page"
  const valuesLine = ({ method, path, values, left_out: more }) => (
    `${method} ${path.split("?")[0]}: ${values.join(", ")}${more ? `. ${more} more are left out` : ""}`);
  const sendsLine = ({ usual, planned }) => `About ${usual} requests, at most ${planned}, one after the other.`;
  const CHANGES = "Each of these can change data.";

  // For the captured request with this id.
  function open(app, id) {
    const session = app.sessionId();
    const { backdrop, form, body, footer, element, button } = root.SniperAtOnce.frame(app.document, "Check inputs");
    const warns = element("p", "recon-help recon-warning"), what = element("p", "recon-help at-once-what");
    const says = element("p", "recon-help"), values = element("div", "at-once-answers around-ways");
    says.setAttribute("role", "status");
    values.hidden = true;
    body.append(warns, what, says, values);
    const send = button("primary-action", "Check"), cancel = button("secondary-action", "Cancel", () => close());
    send.type = "submit";
    send.disabled = true;
    footer.append(cancel, send);
    const going = new AbortController();
    const dismiss = app.openDialog(backdrop, () => going.abort());
    const close = () => dismiss();
    let plan = null;

    function say(line, isError = false) {
      says.textContent = line;
      says.classList.toggle("recon-warning", isError);
    }

    // The answer, or nothing when it is said why there is none.
    async function ask(asks) {
      try {
        const response = await app.request("/api/access/inputs", {
          method: "POST", headers: { "content-type": "application/json" },
          body: JSON.stringify({ session_id: session, request: id, ...asks }), signal: going.signal,
        });
        if (!response.ok) throw new Error(await response.text() || "Sniper did not send it. Try again.");
        return await response.json();
      } catch (error) {
        if (!going.signal.aborted) say(error.message, true);
        return null;
      }
    }

    function draw(result) {
      say(result.says);
      const [first] = result.values;
      // The line above has said it of them all.
      const isSaid = result.values.every(({ came, says: why }) => came === "unclear" && why === first.says);
      const told = isSaid ? [] : result.values.filter(({ came }) => came !== "nothing");
      values.replaceChildren(...told.map(({ name, came, says: how, finding, request }) => {
        if (came === "unclear") return element("p", "recon-help at-once-what", `${name}: ${how}`);
        const node = button("secondary-action", how, () => {
          close();
          if (finding) app.openFinding(finding);
          else app.openRow(request);
        });
        node.title = finding ? "Open in Findings" : "Open in HTTP";
        return node;
      }));
      values.hidden = !told.length;
    }

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (send.disabled) return;
      send.disabled = true;
      cancel.textContent = "Stop";
      say("Sending…");
      // Whoever presses it has read the warning.
      const result = await ask({ can_change: plan.can_change });
      if (going.signal.aborted) return;
      cancel.textContent = "Close";
      footer.replaceChildren(cancel);
      cancel.focus();
      if (result) draw(result);
    });
    cancel.focus();
    return ask({ preview: true }).then((answer) => {
      if (!answer) return;
      plan = answer;
      if (plan.can_change) warns.textContent = CHANGES;
      what.textContent = valuesLine(plan);
      say(sendsLine(plan));
      send.disabled = false;
      // Enter must not send what can change data.
      if (!plan.can_change) send.focus();
    });
  }

  const api = { open, sendsLine, valuesLine };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperInputs = api;
})(typeof window !== "undefined" ? window : globalThis);
