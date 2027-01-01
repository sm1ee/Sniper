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

  const api = { PLACES, FOR_A_SCRIPT, STARTER, EXAMPLES, isUsedIn, isUsedEverywhere, placesLine, isSameValue };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperScriptRule = api;
})(typeof window === "undefined" ? globalThis : window);
