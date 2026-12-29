// Check change: the dialog of Replay for one write as another account, with a
// GET, or a query of GraphQL, before and after it that tells whether it took
// effect. The server sends them and judges (src/access/change.rs).
(function (root) {
  "use strict";
  const METHODS = ["POST", "PUT", "PATCH", "DELETE"];
  const VERDICTS = { changed: "Changed", unchanged: "Unchanged", refused: "Refused", unclear: "Unclear" };

  // `renewed` is a sentence of its own: the GET went out with newer values.
  function resultLine({ verdict, why, renewed }) {
    const line = [VERDICTS[verdict], why].filter(Boolean).join(": ");
    return renewed ? `${line.replace(/\.$/, "")}. ${renewed}` : line;
  }

  function changeLine({ at, old, new: now }) {
    const what = at || "body";
    if (old === undefined) return `${what}: ${now} is new`;
    return now === undefined ? `${what}: ${old} is gone` : `${what}: ${old} → ${now}`;
  }

  const lookLabel = ({ number, path, operation, owner }) => [`#${number} ${operation || path}`, owner].filter(Boolean).join(" · ");

  // The rows as they went: "Look 1 · 200", "Look 2 · 200", "Write · 403".
  function rowLabels(sent) {
    let looks = 0;
    return sent.map(({ does, status }) => `${does === "look" ? `Look ${looks += 1}` : "Write"} · ${status ?? "no answer"}`);
  }

  // What a finding of it says, for the person to change.
  function finding({ changes, more, sent }, summary, whom) {
    const numbers = (does) => sent.filter((row) => row.does === does && row.number).map((row) => `#${row.number}`).join(", ");
    return {
      title: `${summary.split("?")[0]} takes effect${whom}`,
      severity: "high",
      note: [
        ...changes.map(changeLine), ...(more ? [`${more} more`] : []),
        `Write: ${numbers("write")}. Looks: ${numbers("look")}.`,
      ].join("\n"),
    };
  }

  // `send` is the request as /api/replay/send takes it, and `summary` is what
  // the dialog says of it.
  function open(app, { send: asked, summary }) {
    const session = app.sessionId();
    const { backdrop, form, body, footer, element, button, warning } = root.SniperAtOnce.frame(app.document, "Check change");
    const field = (label) => {
      const wrap = element("label", "settings-field"), list = element("select");
      wrap.append(element("span", "", label), list);
      return [wrap, list];
    };
    const [asField, as] = field("Send as"), [lookField, look] = field("Look at");
    const option = (value, text) => Object.assign(element("option", "", text), { value });
    const says = element("p", "recon-help"), changes = element("ul", "check-change-list"), rows = element("div", "at-once-answers");
    says.setAttribute("role", "status");
    body.append(element("p", "recon-help at-once-what", summary), asField, lookField, says, changes, rows);
    const send = button("primary-action", "Send"), cancel = button("secondary-action", "Cancel", () => (run ? run.stop() : close()));
    send.type = "submit";
    footer.append(cancel, send);

    let going = null, run = null, plan = null, isDone = false;
    const dismiss = app.openDialog(backdrop, () => going?.abort());
    const close = () => dismiss();
    const offered = () => [...(plan?.looks || []), ...(plan?.others || [])];

    function lock() {
      as.disabled = look.disabled = !!going || isDone;
      send.disabled = !!going || !plan || !look.value;
    }

    // Send again stands away from Stop, as it writes once more.
    function offer(isAgain) {
      send.className = isAgain ? "secondary-action run-again" : "primary-action";
      send.textContent = isAgain ? "Send again" : "Send";
      footer.replaceChildren(...(isAgain ? [send, cancel] : [cancel, send]));
    }

    function draw({ line = "", warns = false, result } = {}) {
      lock();
      lookField.hidden = !offered().length;
      says.textContent = line;
      says.classList.toggle("recon-warning", warns);
      const told = result?.changes || [], sent = result?.sent || [], labels = rowLabels(sent);
      changes.replaceChildren(...told.map((change) => element("li", "", changeLine(change))),
        ...(result?.more ? [element("li", "", `${result.more} more`)] : []));
      changes.hidden = !told.length;
      rows.replaceChildren(...sent.map((row, index) => {
        const node = button("secondary-action", labels[index], () => {
          close();
          app.openRow(row.request);
        });
        node.disabled = !row.request;
        node.title = row.why || "Open in HTTP";
        return node;
      }));
      rows.hidden = !sent.length;
    }

    // What the first choice stands for, and which accounts there are, is known
    // once the server has said it.
    const whom = () => {
      if (as.value.startsWith("as:")) return { as: as.value.slice(3) };
      return as.value === "signed-out" ? { signed_out: true } : {};
    };

    async function ask(more) {
      going?.abort();
      const mine = going = new AbortController();
      const path = "/api/access/change", body = { session_id: session, ...asked, ...whom(), ...more };
      if (more.preview) lock();
      else {
        cancel.textContent = "Stop";
        offer(false);
        draw();
      }
      let answer = null, error = null, status = 0;
      try {
        if (!more.preview) run = root.SniperAtOnce.ask(app, { path, body, signal: mine.signal, says, planned: plan.planned });
        const response = await (run?.answer ?? app.request(path, {
          method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body), signal: mine.signal,
        }));
        status = response.status;
        if (!response.ok) throw new Error(await response.text() || "Sniper did not send it. Try again.");
        answer = await response.json();
      } catch (failed) {
        error = failed;
      }
      if (mine.signal.aborted) return null;
      going = run = null;
      return { answer, error, status };
    }

    async function preview(first) {
      plan = null;
      const got = await ask({ preview: true });
      if (!got) return;
      if (got.error) return draw({ line: got.error.message, warns: true });
      plan = got.answer;
      if (first) {
        const { accounts, carries } = plan;
        as.replaceChildren(...accounts.map((name) => option(`as:${name}`, name)), option("signed-out", "Signed out"), option("written", "As written"));
        const other = accounts.find((name) => name !== carries);
        as.value = other === undefined ? "written" : `as:${other}`;
        // What that account was shown itself is no look at somebody else's.
        if (other !== undefined) return preview();
      }
      const before = look.value, all = offered();
      // One that does not show the change would say that there was none.
      look.replaceChildren(...(plan.looks.length ? [] : [option("", "Choose…")]), ...all.map((it) => option(it.request, lookLabel(it))));
      look.value = all.some((it) => it.request === before) ? before : plan.looks[0]?.request ?? "";
      ready();
    }

    function ready() {
      if (!offered().length) return draw({ line: plan.no_look, warns: true });
      draw({ line: look.value ? `At most ${plan.planned} requests.` : "Choose a request that shows the change." });
      if (look.value) says.append(warning());
    }

    as.addEventListener("change", () => preview());
    look.addEventListener("change", ready);
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (going || !plan || !look.value) return;
      const name = whom();
      const got = await ask({ look: look.value });
      if (!got) return;
      cancel.textContent = "Close";
      const { answer: result, error, status } = got;
      // The write went out once, and goes again only by a button that says so.
      isDone = status !== 400 && result?.verdict !== "not_sent";
      offer(isDone);
      if (isDone) cancel.focus();
      if (error) return draw({ line: error.message, warns: true });
      draw({ line: resultLine(result), warns: result.verdict === "not_sent", result });
      if (result.verdict !== "changed") return;
      const write = result.sent.find((row) => row.does === "write").request;
      const sender = name.as ? ` as ${name.as}` : name.signed_out ? " signed out" : "";
      footer.append(button("primary-action", "Add finding…", () => {
        close();
        app.askForFinding(write, finding(result, summary, sender));
      }));
    });
    cancel.focus();
    return preview(true).then(() => as.focus());
  }

  const api = { METHODS, changeLine, finding, open, resultLine, rowLabels };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperCheckChange = api;
})(typeof window !== "undefined" ? window : globalThis);
