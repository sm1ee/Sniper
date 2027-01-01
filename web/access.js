// Check access: the dialog that says what would go out, and the Access tab of
// Scan with what each account was given. The server chooses, sends and judges
// (src/access.rs).
(function (root) {
  "use strict";
  const POLL_MS = 1_000;
  // sniper-cli or the agent can start one at any time.
  const IDLE_MS = 10_000;
  const VERDICTS = { same: "Same", different: "Different", refused: "Refused", unclear: "Unclear" };
  // As LeftOut::words says them.
  const LEFT_OUT = {
    duplicate: "duplicates", method: "not GET or HEAD", web_socket: "WebSocket or CONNECT", static_file: "static files",
    signs_out: "signing out", mutation: "GraphQL mutations", no_text: "GraphQL without its text", no_sign_in: "without a sign-in", key_in_url: "with a key in the URL",
    out_of_scope: "outside Scope", guess: "guessed by Sniper", no_other_account: "without another account", gone: "no longer in HTTP",
  };
  // The columns that every check has; an account's is `as:` and its name.
  const OWNER = "owner", NOBODY = "signed_out", CACHE = "cache";
  const COLUMNS = { [OWNER]: "Owner", [NOBODY]: "Signed out", [CACHE]: "Cache" };
  const LEAVES = "A hit leaves a copy of your page in the cache under a random name. Use a test account.";

  const count = (number, what) => `${number.toLocaleString()} ${what}${number === 1 ? "" : "s"}`;

  // "40 duplicates, 12 static files", the most first.
  function leftOutLine(leftOut) {
    return Object.entries(leftOut || {}).sort((a, b) => b[1] - a[1])
      .map(([why, number]) => {
        const words = LEFT_OUT[why] || why;
        return `${number.toLocaleString()} ${number === 1 ? words.replace(/s$/, "") : words}`;
      }).join(", ");
  }

  // For one request, `asked` is how many choose to send it. `cache` is the most
  // that go out through a cache too.
  function countsLine({ chosen, endpoints, left_out: leftOut }, asked = 0, cache = 0) {
    const requests = count(chosen, "request");
    if (!endpoints) return `${requests}, none to check: ${chosen === 1 ? leftOutLine(leftOut).replace(/^1 /, "") : leftOutLine(leftOut)}.`;
    if (!asked) return "Choose one above.";
    if (chosen === 1) return cache ? `At most ${count(2 + asked + cache, "request")}. ${LEAVES}` : `${count(2 + asked, "request")}.`;
    const line = `${endpoints.toLocaleString()} of ${requests}: GET, HEAD and GraphQL queries, no duplicates.`;
    return cache ? `${line} At most ${cache.toLocaleString()} more through a cache. ${LEAVES}` : line;
  }

  const nameOfColumn = (column) => COLUMNS[column] || column.slice(3);
  const nameOf = ({ path, operation }) => operation ? `${path} · ${operation}` : path;

  function answerAt(row, column) {
    if (column === OWNER) return row.owner_answer;
    if (column === NOBODY || column === CACHE) return row[column];
    return row.accounts?.[column.slice(3)];
  }

  // What a cell says, and what a pointer over it says more.
  function cellOf(row, column) {
    const answer = answerAt(row, column);
    if (column === OWNER) {
      const status = answer?.status ? String(answer.status) : "", why = row.not_judged;
      const got = why && why !== `The owner gets ${status}` ? why : status;
      return { text: [row.owner, got].filter(Boolean).join(" · "), verdict: "", title: row.owner ? `Carries the sign-in of ${row.owner}` : "" };
    }
    if (!answer) return { text: column === `as:${row.owner}` ? "Owner" : "—", verdict: "", title: "" };
    const got = answer.status ? `Answered ${answer.status}` : "";
    return {
      text: VERDICTS[answer.verdict] || "—", verdict: answer.verdict || "", title: [answer.why, got].filter(Boolean).join(". "),
    };
  }

  function sortRows(rows, { key, direction }) {
    if (!key) return rows;
    const value = (row) => {
      if (key === "method") return row.method;
      if (key === "path") return row.host + nameOf(row);
      return cellOf(row, key).text;
    };
    const turn = direction === "desc" ? -1 : 1;
    return [...rows].sort((a, b) => turn * value(a).localeCompare(value(b), "en-US", { numeric: true }) || a.number - b.number);
  }

  function notJudgedLine(rows) {
    const reasons = new Map();
    for (const { not_judged: why } of rows) if (why) reasons.set(why, (reasons.get(why) || 0) + 1);
    const [often] = [...reasons].sort((a, b) => b[1] - a[1]), unjudged = [...reasons.values()].reduce((sum, times) => sum + times, 0);
    return often ? `${unjudged.toLocaleString()} of ${count(rows.length, "endpoint")} ${unjudged === 1 ? "was" : "were"} not judged${reasons.size > 1 ? ", most often" : ""}: ${often[0].replace(/\.$/, "")}.` : "";
  }

  // Where no row stands out: why, when that is no good news.
  function nothingLine({ running, rows, ended }) {
    if (running) return "Checking…";
    if (!rows.length) return "";
    return [
      "Nothing stands out.",
      notJudgedLine(rows),
      ...(ended || []).map((name) => `${name} looks signed out.`),
    ].filter(Boolean).join(" ");
  }

  // The column a row is compared at when none was pressed: whose answer it is
  // that makes it stand out.
  function columnOf(row, columns) {
    const others = columns.filter((column) => column !== OWNER && answerAt(row, column)?.request);
    return others.find((column) => answerAt(row, column).verdict === "same") || others[0] || OWNER;
  }

  function createController(app) {
    const { document } = app;
    const at = (id) => document.getElementById(id);
    const els = Object.fromEntries(["Checks", "ChecksBox", "Counts", "Detail", "DetailCount", "Empty", "Form", "Head", "LeftOut", "Meta", "Modal",
      "OtherTitle", "OwnerTitle", "Panes", "Rows", "Start", "Stop", "Views", "Which", "Whom"].map((part) => [part, at(`access${part}`)]));
    let session = null, visible = false, timer = 0, loads = 0;
    let checks = null, seen = "", open = null, all = null, sort = { key: "", direction: "asc" }, columns = [];
    let selected = null, shown = "";
    // What the dialog was opened for, and what the server counted.
    let asked = null;
    // Who was asked last, by session: mostly the next request is for the same.
    const ticked = new Map();
    // The check that was read last and the cell marked in it, by session.
    const places = new Map();

    async function call(path, body) {
      const response = await app.request(path, body && {
        method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body),
      });
      if (!response.ok) throw new Error(await response.text() || "Sniper did not take that. Try again.");
      return response.json();
    }

    const element = (tag, className, text) => {
      const node = document.createElement(tag);
      if (className) node.className = className;
      if (text !== undefined) node.textContent = text;
      return node;
    };

    // --- The dialog ---

    function box(name, label, on, type = "checkbox") {
      const line = element("label", "recon-check"), input = element("input");
      input.type = type;
      input.checked = on;
      if (type === "radio") input.name = "accessWhich";
      input.value = name;
      line.append(input, element("span", "", label));
      return line;
    }

    const boxes = () => [...els.Whom.querySelectorAll("input")];

    function drawForm(why = "") {
      const { busy, counts } = asked, on = boxes().filter((box) => box.checked).map((box) => box.value);
      const cache = on.includes(CACHE) ? counts?.cache_requests : 0, asks = on.filter((value) => value !== CACHE).length;
      els.Counts.textContent = why || (counts ? countsLine(counts, asks, cache) : "Counting…");
      els.Counts.classList.toggle("recon-warning", !!why);
      els.Counts.title = counts ? leftOutLine(counts.left_out) : "";
      els.Start.disabled = busy || !counts?.endpoints || !asks;
    }

    async function choose(which) {
      const mine = asked;
      mine.requests = which === "all" ? mine.all : [mine.id];
      mine.counts = null;
      drawForm();
      const requests = mine.requests;
      try {
        const counts = await call("/api/access/checks", { session_id: mine.session, requests, preview: true });
        if (asked !== mine || mine.requests !== requests) return;
        mine.counts = counts;
        const on = new Map([...(ticked.get(mine.session) || []), ...boxes().map((box) => [box.value, box.checked])]);
        els.Whom.replaceChildren(
          element("span", "", "Send as"),
          ...counts.accounts.map((name) => box(`as:${name}`, name, on.get(`as:${name}`) || false)),
          box(NOBODY, "Signed out", on.get(NOBODY) ?? true),
          ...(counts.cache_requests ? [box(CACHE, "Through a cache", on.get(CACHE) || false)] : []),
        );
        drawForm();
      } catch (error) {
        if (asked === mine && mine.requests === requests) drawForm(error.message);
      }
    }

    // For the request with this id, or for all that HTTP history shows.
    async function ask(id) {
      const mine = asked = { session: app.sessionId(), id, all: [], requests: [], counts: null, busy: false, focus: document.activeElement };
      const row = app.row(id) || open?.rows.find((it) => it.request === id), cancel = els.Form.querySelector("[data-close]");
      const what = row ? `${row.method} ${nameOf({ ...row, path: row.path.split("?")[0] })}` : "This request";
      els.Which.replaceChildren(element("p", "recon-help", what));
      els.Whom.replaceChildren();
      drawForm();
      els.Modal.classList.remove("hidden");
      cancel.focus();
      try {
        const { ids, more } = await app.shownRequests();
        if (asked !== mine) return;
        mine.all = ids;
        if (ids.length > 1) {
          const label = `${more ? "The first" : "All"} ${ids.length.toLocaleString()} shown in HTTP`;
          els.Which.replaceChildren(box("one", what, true, "radio"), box("all", label, false, "radio"));
        }
        await choose("one");
        if (asked === mine && !els.Start.disabled && document.activeElement === cancel) els.Start.focus();
      } catch (error) {
        if (asked === mine) drawForm(error.message);
      }
    }

    function close() {
      const focus = asked?.focus;
      asked = null;
      els.Modal.classList.add("hidden");
      app.restoreFocus(focus);
    }

    async function start() {
      const mine = asked;
      if (!mine || els.Start.disabled) return;
      const ticks = boxes().map((box) => [box.value, box.checked]), on = ticks.filter(([, checked]) => checked).map(([value]) => value);
      mine.busy = true;
      drawForm();
      try {
        const check = await call("/api/access/checks", {
          session_id: mine.session, requests: mine.requests, signed_out: on.includes(NOBODY),
          as: on.filter((value) => value.startsWith("as:")).map((value) => value.slice(3)),
          ...(on.includes(CACHE) && { through_cache: true }),
        });
        ticked.set(mine.session, new Map([...(ticked.get(mine.session) || []), ...ticks]));
        if (asked === mine) close();
        if (mine.session === app.sessionId()) await openCheck(check.id);
      } catch (error) {
        mine.busy = false;
        if (asked === mine) drawForm(error.message);
      }
    }

    els.Which.addEventListener("change", (event) => choose(event.target.value));
    els.Whom.addEventListener("change", ({ target }) => {
      // What a cache gives away is what it gives to somebody signed out.
      const [nobody, cache] = [NOBODY, CACHE].map((name) => boxes().find((box) => box.value === name));
      if (target === cache && cache.checked) nobody.checked = true;
      if (target === nobody && cache && !nobody.checked) cache.checked = false;
      drawForm();
    });
    els.Form.addEventListener("submit", (event) => {
      event.preventDefault();
      start();
    });
    els.Modal.addEventListener("click", (event) => {
      if (event.target === els.Modal || event.target.closest("[data-close]")) close();
    });

    // --- The table ---

    const rowsShown = () => {
      const rows = open?.rows || [];
      return sortRows(all ? rows : rows.filter((row) => row.stands_out), sort);
    };

    function drawHead() {
      const next = open ? [OWNER, ...open.accounts.map((name) => `as:${name}`), ...(open.signed_out ? [NOBODY] : []), ...(open.through_cache ? [CACHE] : [])] : [];
      // The widths a person dragged are the cells' own.
      if (next.join("\n") !== columns.join("\n") || !els.Head.firstChild) {
        columns = next;
        const row = element("tr");
        for (const [key, label] of [["method", "Method"], ["path", "Endpoint"], ...columns.map((column) => [
          column, nameOfColumn(column)])]) {
          const head = element("th", "table-sortable", `${label} `);
          head.dataset.accessSort = key;
          const [sign, grip] = [element("span", "table-sort-indicator", "↕"), element("span", "table-col-resize")];
          for (const part of [sign, grip]) part.setAttribute("aria-hidden", "true");
          head.append(sign, grip);
          row.append(head);
        }
        els.Head.replaceChildren(row);
        // Every column has its width before Endpoint gets the rest.
        els.Head.parentElement.style.setProperty("--columns", columns.length);
      }
      for (const head of els.Head.querySelectorAll("[data-access-sort]")) {
        const key = head.dataset.accessSort, on = key === sort.key, up = sort.direction === "asc";
        head.classList.toggle("active", on);
        head.setAttribute("aria-sort", on ? (up ? "ascending" : "descending") : "none");
        head.querySelector(".table-sort-indicator").textContent = on ? (up ? "↑" : "↓") : "↕";
        const gone = key.startsWith("as:") && !!open?.ended?.includes(key.slice(3));
        head.classList.toggle("access-ended", gone);
        head.title = gone ? `${key.slice(3)} looks signed out` : "";
      }
    }

    function drawRows() {
      const rows = rowsShown();
      els.Rows.replaceChildren(...rows.map((row) => {
        const line = element("tr", row.request === selected?.request ? "recon-selected" : "");
        line.dataset.request = row.request;
        const path = element("td", "recon-url-cell", nameOf(row));
        path.title = `#${row.number} ${row.host}${nameOf(row)}`;
        line.append(element("td", "recon-method", row.method), path);
        for (const column of columns) {
          const { text, verdict, title } = cellOf(row, column);
          const cell = element("td", "access-cell"), got = answerAt(row, column);
          cell.dataset.column = column;
          cell.title = title;
          if (row.request === selected?.request && column === selected.column) cell.classList.add("access-open");
          const marked = verdict === "same" && row.stands_out && column !== NOBODY;
          cell.append(element("span", marked ? "detail-chip warn" : got ? "" : "access-none", text));
          line.append(cell);
        }
        return line;
      }));
      // Several hosts are told apart, one is said once.
      const hosts = new Set((open?.rows || []).map((row) => row.host));
      if (hosts.size > 1) {
        [...els.Rows.children].forEach((line, index) => {
          line.children[1].prepend(element("span", "access-host", rows[index].host.replace(/^https?:\/\//, "")));
        });
      }
      els.Empty.textContent = !checks ? "" : !open ? "No checks yet. In HTTP, right-click a request and choose Check ▸ Check access…"
        : rows.length ? "" : nothingLine(open);
      els.Empty.hidden = !els.Empty.textContent;
    }

    function draw() {
      const standing = open?.stand_out || 0, done = open?.rows.length || 0;
      for (const tab of els.Views.children) {
        const its = (tab.dataset.accessView === "all") === !!all;
        tab.classList.toggle("active", its);
        tab.setAttribute("aria-selected", String(its));
        tab.textContent = tab.dataset.accessView === "all" ? `All ${done.toLocaleString()}` : `Stands out ${standing.toLocaleString()}`;
      }
      els.Views.classList.toggle("hidden", !open);
      els.Meta.textContent = !open ? "" : open.running
        ? `${done.toLocaleString()} of ${count(open.endpoints, "endpoint")}, ${count(open.sent, "request")} sent${open.failed ? `, ${open.failed.toLocaleString()} failed` : ""}`
        : open.stopped ? `Stopped at ${done.toLocaleString()} of ${count(open.endpoints, "endpoint")}` : "";
      const left = leftOutLine(open?.left_out);
      // The empty table says it itself.
      const unjudged = open && !open.running && rowsShown().length ? notJudgedLine(open.rows) : "";
      els.LeftOut.textContent = [unjudged, left && `Left out: ${left}`].filter(Boolean).join(" ");
      els.LeftOut.hidden = !els.LeftOut.textContent;
      els.Stop.classList.toggle("hidden", !open?.running);
      els.ChecksBox.classList.toggle("hidden", !(checks?.length > 1));
      els.Checks.replaceChildren(...(checks || []).map((check) => {
        const option = element("option", "", `${app.formatTime(check.started_at)} · ${count(check.endpoints, "endpoint")}`);
        option.value = check.id;
        option.selected = check.id === open?.id;
        return option;
      }));
      drawHead();
      drawRows();
    }

    // --- One answer beside the owner's ---

    async function compare() {
      const row = open?.rows.find((it) => it.request === selected?.request);
      els.Detail.hidden = !row;
      if (!row) return void (shown = "");
      const own = row.owner_answer, other = selected.column === OWNER ? null : answerAt(row, selected.column);
      const key = [own?.request, other?.request].join(" ");
      if (key === shown) return;
      shown = key;
      const title = (name, answer) => [name, answer?.number && `#${answer.number}`, answer?.status].filter(Boolean).join(" · ");
      els.OwnerTitle.textContent = title(row.owner || "Owner", own);
      els.OtherTitle.textContent = title(nameOfColumn(selected.column), other);
      els.Panes.classList.toggle("access-alone", !other);
      els.DetailCount.textContent = "";
      const [before, after] = await Promise.all([own, other].map((it) => it?.request && app.record(it.request)));
      if (shown !== key) return;
      app.drawResponse("owner", own?.request, before, own?.why);
      if (!other) return;
      app.drawResponse("other", other.request, after, other.why);
      if (!before?.response || !after?.response) return;
      try {
        const changes = await app.compare(before, after);
        if (shown !== key) return;
        els.DetailCount.textContent = app.countLabel(changes);
        app.paint(changes, after);
      } catch (error) {
        if (shown === key) els.DetailCount.textContent = error.message;
      }
    }

    function select(request, column) {
      const row = open?.rows.find((it) => it.request === request);
      if (!row) return;
      const has = column && answerAt(row, column)?.request;
      selected = { request, column: has ? column : columnOf(row, columns) };
      drawRows();
      // First, as the answers take half of the list when they open.
      compare();
      // By the row, which is wider than the list, it would go back to its left edge.
      els.Rows.querySelector(".access-open")?.scrollIntoView({ block: "nearest", inline: "nearest" });
    }

    // The request of the answer that is marked.
    function marked() {
      const row = open?.rows.find((it) => it.request === selected?.request);
      return row && (answerAt(row, selected.column)?.request || row.request);
    }

    function closeDetail() {
      selected = null;
      drawRows();
      compare();
    }

    // --- Reading ---

    // The check with this id. With none, the one that is open, or one that has
    // begun since the last look.
    async function load(asked) {
      clearTimeout(timer);
      const mine = ++loads, its = session;
      try {
        const query = `session_id=${encodeURIComponent(its)}`;
        const list = (await call(`/api/access/checks?${query}`)).checks;
        // Nothing is new, so nothing is drawn anew under the pointer.
        const now = JSON.stringify(list);
        const same = now === seen && !open?.running && (!asked || asked === open?.id);
        const begun = !asked && list[0]?.running && checks && !checks.some((check) => check.id === list[0].id);
        const place = !open && places.get(its);
        const id = begun ? list[0].id : asked || open?.id || place?.id;
        const wanted = !same && (list.find((check) => check.id === id) || list[0]);
        const next = wanted && await call(`/api/access/checks/${wanted.id}?${query}`);
        if (mine !== loads || its !== session) return;
        if (!same && next?.id !== open?.id) {
          selected = null;
          // With nobody else asked nothing can stand out, but for a cache. And one
          // endpoint has nothing to stand out from: its answers are what was asked.
          all = next ? next.endpoints === 1 || (!next.accounts.length && !next.through_cache) : null;
          sort = { key: "", direction: "asc" };
          if (place && next?.id === place.id) ({ all, sort, selected } = place);
        }
        if (!same) {
          [checks, seen, open] = [list, now, next || null];
          draw();
          if (place && selected) select(selected.request, selected.column);
          compare();
        }
      } catch (error) {
        if (mine === loads) [els.Meta.textContent, seen] = [error.message, ""];
      }
      if (mine === loads && visible) timer = setTimeout(load, open?.running ? POLL_MS : IDLE_MS);
    }

    async function openCheck(id) {
      app.showScreen();
      await load(id);
      if (checks && !checks.some((check) => check.id === id)) app.toast("This check is no longer kept.", "info");
    }

    els.Head.addEventListener("click", (event) => {
      const key = event.target.closest(".table-col-resize") ? "" : event.target.closest("[data-access-sort]")?.dataset.accessSort;
      if (!key) return;
      sort = { key, direction: sort.key === key && sort.direction === "asc" ? "desc" : "asc" };
      drawHead();
      drawRows();
    });
    // Marks the cell under the pointer. On an answer it is about the request
    // that got it, and else about that of the row.
    function pressed(event) {
      const line = event.target.closest("[data-request]");
      if (!line) return null;
      const column = event.target.closest("[data-column]")?.dataset.column;
      select(line.dataset.request, column);
      const row = open.rows.find((it) => it.request === line.dataset.request), answer = column && answerAt(row, column);
      const [id, answered] = answer?.request ? [answer.request, { method: row.method, status: answer.status }] : [row.request];
      return [id, answered, row.host];
    }
    els.Rows.addEventListener("click", (event) => {
      const at = pressed(event);
      // The first click has drawn the row anew, so no dblclick comes from it.
      if (at && event.detail === 2) app.jump(at[0]);
    });
    els.Rows.addEventListener("contextmenu", (event) => {
      const at = pressed(event);
      if (!at) return;
      event.preventDefault();
      app.menu(event, ...at);
    });
    els.Views.addEventListener("click", (event) => {
      const tab = event.target.closest("[data-access-view]");
      if (!tab) return;
      all = tab.dataset.accessView === "all";
      draw();
    });
    els.Checks.addEventListener("change", () => load(els.Checks.value));
    els.Stop.addEventListener("click", async () => {
      els.Stop.disabled = true;
      // One that has just ended has nothing to stop.
      await call(`/api/access/checks/${open.id}/stop`, { session_id: session }).catch(() => {});
      els.Stop.disabled = false;
      load();
    });
    els.Detail.querySelector("[data-detail-close]").addEventListener("click", closeDetail);
    document.addEventListener("keydown", (event) => {
      if (!visible) return;
      const step = app.arrowStep(event), aside = app.arrowStep(event, ["ArrowLeft", "ArrowRight"]);
      if (!step && !aside) return;
      const rows = rowsShown(), now = rows.findIndex((row) => row.request === selected?.request);
      if (aside) {
        const answered = now < 0 ? [] : columns.filter((column) => answerAt(rows[now], column)?.request);
        const column = answered[answered.indexOf(selected?.column) + aside];
        if (!column) return;
        event.preventDefault();
        return void select(selected.request, column);
      }
      const next = rows[now < 0 ? (step > 0 ? 0 : rows.length - 1) : now + step];
      if (!next) return;
      event.preventDefault();
      select(next.request, selected?.column);
    });

    function syncSession() {
      if (session === app.sessionId()) return;
      if (open) places.set(session, { id: open.id, all, sort, selected });
      session = app.sessionId();
      if (asked) close();
      ++loads;
      clearTimeout(timer);
      [checks, seen, open, selected] = [null, "", null, null];
      draw();
      compare();
      if (visible) load();
    }

    function setVisible(next) {
      const was = visible;
      visible = next;
      if (!visible) clearTimeout(timer);
      else if (session !== app.sessionId()) syncSession();
      else if (!was) load();
    }

    return { ask, close, marked, openCheck, refresh: () => visible && load(), setVisible, syncSession };
  }

  const api = { answerAt, cellOf, columnOf, countsLine, createController, leftOutLine, nothingLine, sortRows };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperAccess = api;
})(typeof window !== "undefined" ? window : globalThis);
