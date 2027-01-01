// A Replace rule that is a script, and where a rule is used: the code that one
// begins with, its examples, and the words of a row and of a refusal. The engine
// is src/script.rs, and the editor is in web/app.js.
(function (root) {
  "use strict";
  const PLACES = [["proxy", "Proxy"], ["replay", "Replay"], ["fuzzer", "Fuzzer"], ["checks", "Checks"]];
  // What an onResponse writes would be judged as the answer of the server.
  const FOR_A_SCRIPT = ["proxy", "replay", "fuzzer"];

  // No onResponse: with one, each answer waits for its end.
  const STARTER = `function onRequest(request) {
  // request.headers["X-Test"] = "1";
  // request.body = request.body.replace("user", "admin");
  // return reply({ status: 200, body: "" });
  // console.log(request.method, request.path);
}
`;
  // tests/script_rules.rs runs each of them as it stands.
  const EXAMPLES = [{
    label: "Change a JSON value",
    code: `function onRequest(request) {
  if (!request.body.startsWith("{")) return;
  const body = JSON.parse(request.body);
  body.price = 1;
  request.body = JSON.stringify(body);
}
`,
  }, {
    label: "Sign the body",
    code: `const key = "my-key";

function onRequest(request) {
  request.headers["X-Signature"] = hmacSha256(key, request.body);
}
`,
  }, {
    label: "Answer without sending",
    code: `function onRequest(request) {
  if (!request.path.startsWith("/api/me")) return;
  return reply({
    status: 200,
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ role: "admin" }),
  });
}
`,
  }, {
    label: "Change a response",
    code: `function onResponse(response, request) {
  response.body = response.body.replace('"role":"user"', '"role":"admin"');
}
`,
  }, {
    label: "Carry a token over",
    code: `let token = "";

function onResponse(response) {
  const found = /"access_token":\\s*"([^"]+)"/.exec(response.body);
  if (found) token = found[1];
}

function onRequest(request) {
  if (token) request.headers["Authorization"] = "Bearer " + token;
}
`,
  }];

  const isUsedIn = (rule, place) => !rule.used_in || rule.used_in.includes(place);
  const isUsedEverywhere = (rule) => PLACES.every(([place]) => isUsedIn(rule, place));
  // For a row: nothing where it is everywhere.
  const placesLine = (rule) => (isUsedEverywhere(rule) ? ""
    : PLACES.filter(([place]) => isUsedIn(rule, place)).map(([, name]) => name).join(", "));

  // The places of a rule are a list, in any order.
  function isSameValue(one, other) {
    return Array.isArray(one) && Array.isArray(other)
      ? one.length === other.length && one.every((it) => other.includes(it)) : (one ?? null) === (other ?? null);
  }

  // Which messages a script is for, by the functions in its code.
  function messagesLine(code) {
    const own = code.replace(/\/\*[^]*?\*\/|\/\/.*/g, "");
    const has = (name) => new RegExp(`\\b(?:function\\s*\\*?\\s*${name}\\b|${name}\\s*=)`).test(own);
    const messages = ["onRequest", "onResponse"].filter(has).map((name) => name.slice(2)).join(" and ");
    return messages ? messages.replace("and Response", "and response") : "Request";
  }

  const firstLine = (code) => code.split("\n").map((line) => line.trim()).find(Boolean) || "";
  const nameOf = (rule) => rule.description?.trim() || firstLine(rule.replace) || "Script";
  // One that nobody has typed in yet.
  const isBlank = (rule) => !rule.description && (!rule.replace.trim() || rule.replace === STARTER);

  // What the other form of a rule had, for the way back, and the rules whose places
  // the person has chosen. Both are of this window alone.
  const sides = new Map(), chosen = new Set();

  // The fields of a rule that becomes a script, or that is none any more.
  function turned(rule, asScript) {
    const { scope, target, search, replace, regex, case_sensitive, annotation_only_enabled = null, used_in = null } = rule;
    const before = sides.get(rule.id);
    sides.set(rule.id, asScript ? { scope, target, search, replace, regex, case_sensitive, annotation_only_enabled, used_in } : { replace, used_in });
    const on = annotation_only_enabled ?? rule.enabled;
    const next = {
      script: asScript || null, target: "any", search: "", regex: false, case_sensitive: false, annotation_only_enabled: null,
      replace: asScript ? STARTER : "", used_in: used_in || (asScript ? FOR_A_SCRIPT : null), ...before,
    };
    if (chosen.has(rule.id)) next.used_in = used_in;
    // Whether it is on is not of either form.
    if (next.annotation_only_enabled !== null) next.annotation_only_enabled = on;
    return { ...next, enabled: next.annotation_only_enabled === null && on };
  }

  // The rule with this place taken or left. At least one stays.
  function choose(rule, place, on) {
    chosen.add(rule.id);
    const places = PLACES.map(([name]) => name).filter((name) => (name === place ? on : isUsedIn(rule, name)));
    return places.length === PLACES.length ? null : places.length ? places : rule.used_in;
  }

  // The words of the server about the rule on screen, without its name for it, and
  // the line of the code that they are about. `number` is its place in the list.
  function refusal(message, rule, number) {
    let text = String(message).trim();
    const own = `Replace rule ${rule.description?.trim() || number}`;
    if (text.startsWith(`${own}: `)) text = text.slice(own.length + 2);
    else if (text.startsWith(`${own} has invalid regex: `)) text = `Invalid regex: ${text.split("error: ").pop().split("\n")[0]}`;
    else text = text.replace(/^Replace rule /, "Rule ");
    const [, line, said] = /^line (\d+): ([^]*)$/.exec(text) || [];
    return line ? { line: Number(line), text: said } : { line: 0, text: text.charAt(0).toUpperCase() + text.slice(1) };
  }

  // What a test gave, for the window that compares two messages: each pair is the
  // text before the rule and the one after it. `app` makes the text of a message.
  function testView(tested, app) {
    const { row, request, response, answered, error, notes, output } = tested;
    // JSON on one line shows nobody what changed in it, unless that is its spaces.
    const pair = (messages, textOf) => {
      const raw = messages.map((message) => message && textOf(message).replace(/\r\n/g, "\n"));
      const pretty = raw.map((text, at) => text && app.pretty(text, messages[at]));
      return pretty[0] === pretty[1] ? raw : pretty;
    };
    const sent = [request.before, request.after].map((message) => ({ ...message, http_version: row.http_version }));
    const none = answered === "drop" ? "No response: the rule dropped the request." : "No response was captured for this exchange.";
    const view = {
      request: pair(sent, app.requestText),
      response: response ? pair([response.before, response.after], app.responseText) : [none, none],
    };
    const isChanged = ([before, after]) => before !== after;
    const isSame = !isChanged(view.request) && !isChanged(view.response);
    return {
      ...view, notes, output, error: error && refusal(error, {}, 0),
      title: `Test on ${row.method} ${row.host}${row.path} #${row.number}`,
      first: !isChanged(view.request) && isChanged(view.response) ? "response" : "request",
      says: { reply: "Answered by the rule: nothing is sent", drop: "Dropped by the rule: nothing is sent" }[answered]
        || (isSame && !error ? "Nothing changes" : ""),
    };
  }

  const api = {
    PLACES, STARTER, EXAMPLES, isUsedIn, isUsedEverywhere, placesLine, isSameValue,
    messagesLine, nameOf, isBlank, turned, choose, refusal, testView,
  };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperScriptRule = api;
})(typeof window === "undefined" ? globalThis : window);
