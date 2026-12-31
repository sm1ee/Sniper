// Check change: the dialog of Replay for one write as another account or as
// another site, with a GET, or a query of GraphQL, before and after it that tells
// whether it took effect. The server sends them and judges (src/access/change.rs),
// and of another site it only says what came of it. "Also send" has the fields that
// the look shows and the write does not have, and "Leave out" what the write has and
// can go without.
(function (root) {
  "use strict";
  const METHODS = ["POST", "PUT", "PATCH", "DELETE"];
  const VERDICTS = { changed: "Changed", unchanged: "Unchanged", refused: "Refused", unclear: "Unclear" };

  // `went` is how it went as another site, and `renewed` that the GET went out
  // with newer values.
  function resultLine({ verdict, why, went, renewed }) {
    const line = [VERDICTS[verdict], why].filter(Boolean).join(": ");
    const more = [went, renewed].filter(Boolean).join(" ");
    return more ? `${line.replace(/\.$/, "")}. ${more}` : line;
  }

  function changeLine({ at, old, new: now, by_itself }) {
    const what = at || "body";
    if (old === undefined) return `${what}: ${now} is new`;
    if (now === undefined) return `${what}: ${old} is gone`;
    return `${what}: ${old} → ${now}${by_itself ? `, by itself ${by_itself} each time` : ""}`;
  }

  // The rows as they went: "Look 1 · 200", "Look 2 · 200", "Write · 403".
  function rowLabels(sent) {
    let looks = 0;
    return sent.map(({ does, status }) => `${does === "look" ? `Look ${looks += 1}` : "Write"} · ${status ?? "no answer"}`);
  }

  // A text is typed as it is, and anything else as JSON, also where no value is known.
  function typed(text, was) {
    if (typeof was === "string") return text;
    try { return JSON.parse(text); } catch { return text; }
  }

  // What a finding of it says, for the person to change. `left` is what it went without.
  function finding({ verdict, why, went, changes, more, sent, set }, summary, whom, left) {
    const numbers = (does) => sent.filter((row) => row.does === does && row.number).map((row) => `#${row.number}`).join(", ");
    const all = [...changes.map(changeLine), ...(more ? [`${more} more`] : [])];
    const rows = `Write: ${numbers("write")}. Looks: ${numbers("look")}.`;
    // As the server says it (src/access/change/forged.rs).
    const needs = [/Another site has to know (.+?)\.(?= "|$)/, /\. (".+") went out with (?:its|their) value/]
      .map((says) => says.exec(why)?.[1]).filter(Boolean).join(", ");
    if (verdict === "sent") return { title: `Any site ${needs ? `that knows ${needs} ` : ""}can make this change`, note: [why, ...all, went, rows].filter(Boolean).join("\n") };
    return {
      title: `${summary.split("?")[0]} ${set ? `sets ${set.join(", ")}` : "takes effect"}${left ? ` without ${left}` : ""}${whom}`,
      // Without a field that nobody has to give it can be no bug at all.
      ...(left && !whom ? {} : { severity: "high" }),
      note: [...all, ...(left ? [went] : []), rows].join("\n"),
    };
  }

  // `send` is the request as /api/replay/send takes it, and `summary` is what
  // the dialog says of it.
  function open(app, { send: asked, summary }) {
    const session = app.sessionId();
    const { frame, lookLabel } = root.SniperAtOnce;
    const { backdrop, form, body, footer, element, button, warning } = frame(app.document, "Check change");
    const field = (label) => {
      const wrap = element("label", "settings-field"), list = element("select");
      wrap.append(element("span", "", label), list);
      return [wrap, list];
    };
    const [asField, as] = field("Send as"), [lookField, look] = field("Look at"), [leaveField, leave] = field("Leave out");
    const option = (value, text) => Object.assign(element("option", "", text), { value });
    const alsoField = element("details", "settings-field"), also = element("div", "check-change-also"), alsoName = element("summary");
    alsoField.append(alsoName, also);
    const says = element("p", "recon-help"), changes = element("ul", "check-change-list"), rows = element("div", "at-once-answers");
    says.setAttribute("role", "status");
    body.append(element("p", "recon-help at-once-what", summary), asField, lookField, leaveField, alsoField, says, changes, rows);
    const send = button("primary-action", "Send"), cancel = button("secondary-action", "Cancel", () => (run ? run.stop() : close()));
    send.type = "submit";
    footer.append(cancel, send);

    let going = null, run = null, plan = null, isSending = false, isDone = false, usual = "", ours = "", stands = "", fields = [];
    const dismiss = app.openDialog(backdrop, () => going?.abort());
    const close = () => dismiss();
    const offered = () => {
      const all = [...(plan?.looks || []), ...(plan?.others || [])], own = plan?.also_look;
      return own && !all.some((it) => it.request === own.request) ? [...all, own] : all;
    };

    // The list that was just changed stays on while the server counts, or it
    // loses the focus. Another choice ends that count.
    function lock() {
      as.disabled = isSending || isDone || !as.value;
      look.disabled = leave.disabled = isSending || isDone || !plan;
      for (const { box, input } of fields) box.disabled = input.disabled = !!going;
      send.disabled = !!going || !plan || !look.value;
    }

    // Send again stands away from Stop, as it writes once more.
    function offer(isAgain) {
      send.className = isAgain ? "secondary-action run-again" : "primary-action";
      send.textContent = isAgain ? "Send again" : "Send";
      footer.replaceChildren(...(isAgain ? [send, cancel] : [cancel, send]));
    }

    // One of the two: what came of an added field would say nothing of what is gone.
    function showChoices() {
      alsoField.hidden = !plan || !fields.length || !!leave.value;
      leaveField.hidden = !plan?.can_leave_out?.length || fields.some((it) => it.box.checked);
    }

    function draw({ line = "", warns = false, result } = {}) {
      lock();
      lookField.hidden = !offered().length;
      showChoices();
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
      if (as.value === "another-site") return { another_site: true };
      return as.value === "signed-out" ? { signed_out: true } : {};
    };

    const without = () => (leave.value ? { leave_out: leave.value } : {});

    async function ask(more) {
      going?.abort();
      const mine = going = new AbortController();
      isSending = !more.preview;
      const path = "/api/access/change", body = { session_id: session, ...asked, ...whom(), ...more };
      if (more.preview) lock();
      else {
        cancel.textContent = "Stop";
        offer(false);
        draw();
        // What had the focus is off until the end.
        cancel.focus();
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
      isSending = false;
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
        as.replaceChildren(...accounts.map((name) => option(`as:${name}`, name)), option("signed-out", "Signed out"), option("written", "As written"),
          ...(plan.another_site ? [option("another-site", "Another site")] : []));
        const other = accounts.find((name) => name !== carries);
        as.value = other === undefined ? "written" : `as:${other}`;
        // What that account was shown itself is no look at somebody else's.
        if (other !== undefined) return preview();
      }
      drawParts(plan.can_leave_out);
      const before = isChosen() && look.value, all = offered(), { fields: shown } = plan;
      // One that does not show the change would say that there was none.
      look.replaceChildren(...(plan.looks.length ? [] : [option("", "Choose…")]), ...all.map((it) => option(it.request, lookLabel(it))));
      if (before && all.some((it) => it.request === before)) {
        look.value = before;
        return offerFields();
      }
      // One of before is still right: it is not of who sends the write now.
      if (!all.some((it) => it.request === usual)) usual = plan.looks[0]?.request ?? "";
      look.value = ours = usual;
      if (leave.value || !plan.also_look && usual !== (plan.looks[0]?.request ?? "")) return offerFields();
      drawFields(shown);
      chooseLook();
      ready();
    }

    // What a field sets shows on the own page of who sends it, and what is done
    // to somebody else's on theirs.
    const isChosen = () => look.value !== ours;
    function chooseLook() {
      nameFields();
      if (isChosen() || !plan) return;
      const own = fields.some((it) => it.box.checked) && plan.also_look;
      look.value = ours = own ? own.request : usual;
    }

    async function offerFields() {
      const got = look.value ? await ask({ preview: true, look: look.value, ...without() }) : {};
      if (!got) return;
      // Nothing goes before it is said without what.
      if (got.error && leave.value) {
        draw({ line: got.error.message, warns: true });
        send.disabled = true;
        return;
      }
      if (got.answer) plan.goes = got.answer.goes;
      drawFields(got.answer?.fields);
      ready();
    }

    // The names of what the write has, by where they stand. What was chosen stays,
    // where another account's write has it too.
    const PLACES = { body: "Body", query: "Query", header: "Headers", cookie: "Cookies" };
    function drawParts(parts = []) {
      const chosen = leave.value;
      const groups = Object.entries(PLACES).map(([place, label]) => {
        const group = Object.assign(element("optgroup"), { label });
        group.append(...parts.filter((it) => it.in === place).map(({ name }) => option(name, name)));
        return group;
      });
      leave.replaceChildren(option("", "Nothing"), ...groups.filter((group) => group.children.length));
      leave.value = parts.some(({ name }) => name === chosen) ? chosen : "";
    }

    // What went along as another site and was not tried without: the same once more
    // without it. Of several the person chooses.
    function tryWithout(names, hasChanged) {
      isDone = false;
      stands = hasChanged ? "Its values stand there now: type others in the tab first." : "";
      cancel.textContent = "Cancel";
      offer(false);
      leave.value = names.length === 1 ? names[0] : "";
      cancel.focus();
      return offerFields().then(() => (leave.value && !send.disabled ? send : leave).focus());
    }

    // What goes out is said also while it is folded.
    function nameFields() {
      const ticked = fields.filter((it) => it.box.checked).map((it) => it.at);
      alsoName.textContent = ticked.length ? `Also send: ${ticked.join(", ")}` : "Also send";
      showChoices();
    }

    // Another look keeps what was ticked, where it has the field too.
    function drawFields(shown = []) {
      const ticked = new Map(fields.filter((it) => it.box.checked).map((it) => [it.name, it.input.value]));
      fields = shown.map(({ name, value, at = name }) => {
        const box = element("input"), input = element("input"), label = element("label", "recon-check");
        // Several of a list can be the thing, and each has another value.
        const was = typeof value === "string" ? value : JSON.stringify(value) ?? "";
        box.type = "checkbox";
        box.checked = ticked.has(name);
        input.type = "text";
        input.spellcheck = false;
        input.value = ticked.get(name) ?? was;
        input.setAttribute("aria-label", `Value of ${at}`);
        input.addEventListener("input", () => {
          box.checked = true;
          chooseLook();
        });
        box.addEventListener("change", chooseLook);
        label.append(box, element("span", "", at));
        return { name, at, value, was, box, input, label };
      });
      also.replaceChildren(...fields.flatMap(({ label, input }) => [label, input]));
      nameFields();
    }

    function ready() {
      if (!offered().length) return draw({ line: plan.no_look, warns: true });
      const line = [`At most ${plan.planned} requests.`, plan.goes, stands].filter(Boolean).join(" ");
      draw({ line: look.value ? line : "Choose a request that shows the change." });
      if (look.value) says.append(warning());
    }

    as.addEventListener("change", () => preview());
    look.addEventListener("change", offerFields);
    leave.addEventListener("change", offerFields);
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (going || !plan || !look.value) return;
      const name = whom(), ticked = fields.filter((it) => it.box.checked);
      // One that stands there already would show nothing.
      const same = ticked.find((it) => it.input.value === it.was);
      const values = ticked.map((it) => [it.name, typed(it.input.value, it.value)]);
      // It would go out rounded, as the id of somebody else.
      const long = ticked[values.findIndex(([, value]) => Number.isInteger(value) && !Number.isSafeInteger(value))];
      if (same || long) {
        draw({ line: same ? `Type another value for ${same.name}.` : `${long.name} has too many digits. Send it with sniper-cli.`, warns: true });
        alsoField.open = true;
        return (same || long).input.focus();
      }
      const left = leave.value;
      const got = await ask({ look: look.value, ...without(), ...(values.length ? { also: Object.fromEntries(values) } : {}) });
      if (!got) return;
      cancel.textContent = "Close";
      const { answer: result, error, status } = got;
      // The write went out once, and goes again only by a button that says so.
      isDone = status !== 400 && result?.verdict !== "not_sent";
      offer(isDone);
      cancel.focus();
      if (error) return draw({ line: error.message, warns: true });
      draw({ line: resultLine(result), warns: result.verdict === "not_sent", result });
      const rest = result.not_tried_without;
      if (rest) footer.append(button("secondary-action", "Leave out…", () => tryWithout(rest, !!result.changes.length)));
      if (!["changed", "sent"].includes(result.verdict) || !result.changes.length) return;
      const write = result.sent.find((row) => row.does === "write").request;
      const sender = name.as ? ` as ${name.as}` : name.signed_out ? " signed out" : "";
      footer.append(button(result.verdict === "sent" ? "secondary-action" : "primary-action", "Add finding…", () => {
        close();
        app.askForFinding(write, finding(result, summary, sender, left));
      }));
    });
    cancel.focus();
    return preview(true).then(() => as.focus());
  }

  const api = { METHODS, changeLine, finding, open, resultLine, rowLabels, typed };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperCheckChange = api;
})(typeof window !== "undefined" ? window : globalThis);
