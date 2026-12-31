// Check inputs: the dialog for one request, whose values each get a few signs
// that a sound server takes for text. Guess parameters is the same one for names
// that nothing shows. The server sends them, judges and lists what it found
// (src/access/inputs.rs, src/access/params.rs).
(function (root) {
  "use strict";

  // "GET /search: q, sort, page"
  const valuesLine = ({ method, path, values, left_out: more }) => (
    `${method} ${path.split("?")[0]}: ${values.join(", ")}${more ? `. ${more} more are left out` : ""}`);
  const sendsLine = ({ usual, planned, sign_in: name }) => (
    `About ${usual} requests, at most ${planned}, one after the other${name ? `, as ${name}` : ""}.`);
  // "GET /search: 1,462 names, 12 of them from this session"
  const namesLine = ({ method, path, in: place, names, of_the_session: own }) => {
    const count = names.toLocaleString("en-US"), what = place === "headers" ? "headers" : "names";
    return `${method} ${path.split("?")[0]}: ${count} ${what}${own ? `, ${own} of them from this session` : ""}`;
  };
  const guesses = (row) => ["GET", "HEAD"].includes(row?.method);

  const INPUTS = { title: "Check inputs", start: "Check", route: "/api/access/inputs", line: valuesLine, places: [] };
  const NAMES = {
    title: "Guess parameters", start: "Guess", route: "/api/access/params", line: namesLine,
    places: [["query", "Query"], ["headers", "Headers"]],
  };

  // For the captured request with this id.
  function open(app, id, kind = INPUTS) {
    const session = app.sessionId();
    const { backdrop, form, body, footer, element, button, warning } = root.SniperAtOnce.frame(app.document, kind.title);
    const what = element("p", "recon-help at-once-what");
    // What else is tried in which values, and where an address goes or why none does.
    const more = element("div", "access-choices");
    const places = element("div", "at-once-answers");
    let place = kind.places[0]?.[0];
    places.setAttribute("role", "radiogroup");
    places.setAttribute("aria-label", "Where the names go");
    const choices = kind.places.map(([value, label]) => {
      const line = element("label", "recon-check"), input = element("input");
      Object.assign(input, { type: "radio", name: "guessIn", value, checked: value === place });
      input.addEventListener("change", () => {
        place = value;
        start();
        // A click does not focus it in WebKit, and Guess is off for a moment.
        input.focus();
        count();
      });
      line.append(input, element("span", "", label));
      places.append(line);
      return input;
    });
    const says = element("p", "recon-help"), values = element("div", "at-once-answers around-ways");
    says.setAttribute("role", "status");
    values.hidden = true;
    body.append(what, ...(place ? [places] : []), more, says, values);
    const send = button("", ""), cancel = button("secondary-action", "Cancel", () => (run ? run.stop() : close()));
    send.type = "submit";
    send.disabled = true;
    start();
    const going = new AbortController();
    const dismiss = app.openDialog(backdrop, () => going.abort());
    const close = () => dismiss();
    let plan = null, run = null;

    // As it is before a run, without what the last one found.
    function start() {
      send.className = "primary-action";
      send.textContent = kind.start;
      values.replaceChildren();
      values.hidden = true;
      footer.replaceChildren(cancel, send);
    }

    function say(line, isError = false) {
      says.textContent = line;
      says.classList.toggle("recon-warning", isError);
    }

    // The answer, or nothing when it is said why there is none.
    async function ask(asks) {
      try {
        const body = { session_id: session, request: id, in: place, ...asks };
        if (!asks.preview) run = root.SniperAtOnce.ask(app, { path: kind.route, body, signal: going.signal, says, planned: plan.planned });
        const response = await (run?.answer ?? app.request(kind.route, {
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
      say(result.says);
      const [first] = result.values;
      // The line above has said it of them all, unless the check did not come to some.
      const isSaid = !(plan.values?.length > result.values.length) && result.values.every(({ came, says: why, request }) => came === "unclear" && !request && why === first.says);
      const told = isSaid ? [] : result.values.filter(({ came }) => came !== "nothing");
      values.replaceChildren(...told.map(({ name, came, says: how, finding, request }) => {
        const line = came === "unclear" ? `${name}: ${how}` : how;
        // One that is unclear has a row where it showed something once.
        if (!finding && !request) return element("p", "recon-help at-once-what", line);
        const node = button("secondary-action", line, () => {
          close();
          if (finding) app.openFinding(finding);
          else app.openRow(request);
        });
        node.title = finding ? "Open in Findings" : "Open in HTTP";
        // A name that was found is one more value to check, and its row has it.
        if (kind !== NAMES || place !== "query" || came === "unclear" || !request) return node;
        const next = button("secondary-action is-sentence", "Check inputs", () => {
          close();
          open(app, request);
        }), both = element("div", "at-once-answers");
        next.setAttribute("aria-label", `Check inputs of the request with ${name}`);
        both.append(node, next);
        return both;
      }));
      values.hidden = !told.length;
      if (result.finding) {
        footer.append(button("primary-action", "Open in Findings", () => {
          close();
          app.openFinding(result.finding);
        }));
      }
    }

    // Says what would go out.
    async function count() {
      send.disabled = true;
      const answer = await ask({ preview: true });
      // The other place was chosen in between.
      if (!answer || answer.in !== place) return;
      plan = answer;
      what.textContent = kind.line(plan);
      const lines = [...(plan.tries || []), plan.addresses].filter(Boolean);
      // The first one says that a password in it goes out again and again.
      more.replaceChildren(...lines.map((line, at) => element("p", plan.can_lock && !at ? "recon-warning" : "recon-help", line)));
      say(sendsLine(plan));
      if (plan.can_change) says.append(warning());
      send.disabled = false;
    }

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (send.disabled) return;
      for (const input of [send, ...choices]) input.disabled = true;
      start();
      cancel.textContent = "Stop";
      // What had the focus is off until the end.
      cancel.focus();
      // Whoever presses it has read the warning.
      const result = await ask({ can_change: plan.can_change, can_lock: plan.can_lock });
      run = null;
      if (going.signal.aborted) return;
      for (const input of [send, ...choices]) input.disabled = false;
      cancel.textContent = "Close";
      send.className = "secondary-action run-again";
      send.textContent = `${kind.start} again`;
      footer.replaceChildren(send, cancel);
      if (result) draw(result);
      cancel.focus();
    });
    cancel.focus();
    return count().then(() => {
      // Enter must not send what can change data or lock an account.
      if (plan && !plan.can_change && !plan.can_lock) send.focus();
    });
  }

  const guess = (app, id) => open(app, id, NAMES);
  const api = { guess, guesses, namesLine, open, sendsLine, valuesLine };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperInputs = api;
})(typeof window !== "undefined" ? window : globalThis);
