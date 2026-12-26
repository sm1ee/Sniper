/* GraphQL in a request: what each operation asks and its variables, and an
   edit of one put back where it was. The rest of the body or of the URL stays
   as it was written: a number over 2^53 would not survive JSON.stringify. */
(function (root) {
  "use strict";
  const MAX_CHARS = 1024 * 1024;
  // After comments and commas, which GraphQL skips. A search is also often
  // called "query", and is no GraphQL.
  const STARTS_AS_GRAPHQL = /^(?:[\s,]|#[^\n]*\n)*(?:\{|(?:query|mutation|subscription|fragment)\b)/;
  const TOKEN = /"[^"\\]*(?:\\.[^"\\]*)*"|[{}[\],:]|[^\s{}[\],:"]+/g;

  /** The members of the object, or the items of the array, that starts at `from`: where each value lies. */
  function members(json, from = 0) {
    const token = new RegExp(TOKEN);
    token.lastIndex = from;
    const found = [];
    let depth = 0, key, start = null, end = 0;
    for (let match; (match = token.exec(json)); end = token.lastIndex) {
      const [word] = match, closes = word === "}" || word === "]";
      if (depth === 1 && (word === "," || closes)) {
        if (start !== null) found.push({ key, start, end });
        if (closes) return found;
        start = null;
      } else if (depth === 1 && word === ":") {
        key = JSON.parse(json.slice(start, end));
        start = null;
      } else {
        if (depth === 1 && start === null) start = match.index;
        if (word === "{" || word === "[") depth += 1;
        else if (closes) depth -= 1;
      }
    }
    return found;
  }

  function inBody(body) {
    if (!body.includes('"query"')) return null;
    let value;
    try { value = JSON.parse(body); } catch (_) { return null; }
    const objects = Array.isArray(value) ? members(body) : [{ start: 0 }];
    return [value].flat().map((object, index) => {
      if (typeof object?.query !== "string") return null;
      const within = members(body, objects[index].start);
      // Of two members with one name, the last is the one that JSON.parse and most servers read.
      const last = (name) => within.filter((member) => member.key === name).pop();
      const variables = last("variables");
      return {
        query: object.query, name: object.operationName,
        variables: variables ? body.slice(variables.start, variables.end) : "",
        at: { query: last("query"), variables },
      };
    });
  }

  function inUrl(path) {
    const start = path.indexOf("?") + 1;
    if (!start) return null;
    const at = {}, value = {};
    let from = start;
    for (const pair of path.slice(start).split("#")[0].split("&")) {
      const [name] = pair.split("=", 1), begin = from + name.length + 1;
      from += pair.length + 1;
      if (!["query", "variables", "operationName"].includes(name) || !pair.includes("=")) continue;
      at[name] = { start: begin, end: from - 1 };
      try { value[name] = decodeURIComponent(path.slice(begin, from - 1).replace(/\+/g, " ")); } catch (_) { return null; }
    }
    return [{ query: value.query, name: value.operationName, variables: value.variables ?? "", at }];
  }

  function title({ query, name }) {
    // `^` stands at every line: with line breaks among its blanks, the pattern would read the rest of them again from each.
    const named = [...query.matchAll(/^[ \t,]*(query|mutation|subscription)\b\s*([_A-Za-z]\w*)?/gm)];
    const [, type = "query", own = ""] = /^\s*\{/.test(query) ? [] : (typeof name === "string" && named.find((match) => match[2] === name)) || named[0] || [];
    return `${type} ${own || (typeof name === "string" ? name : "")}`.trim();
  }

  /** The operations of a request, or null for one that is not GraphQL. `known` is for one that was, while its query is being written. */
  function operations(request, known = false) {
    if (!request || request.body_encoding === "base64") return null;
    const body = String(request.body ?? ""), path = String(request.path ?? "");
    if (body.length > MAX_CHARS || path.length > MAX_CHARS) return null;
    const found = inBody(body) || inUrl(path);
    if (!found?.length || !found.every((one) => typeof one?.query === "string" && (known || STARTS_AS_GRAPHQL.test(one.query)))) return null;
    return found.map((one) => ({ ...one, title: title(one) }));
  }

  /** The request's body or path with one value changed. Throws for variables that are not JSON. */
  function edited(request, index, field, value) {
    const { at } = operations(request, true)[index];
    const inside = Boolean(inBody(String(request.body ?? "")));
    let next = value;
    if (field === "variables") {
      next = value.trim() || "null";
      JSON.parse(next);
      next = next.match(TOKEN).join("");
    } else if (inside) next = JSON.stringify(value);
    if (!inside) next = encodeURIComponent(next);
    const text = inside ? request.body : request.path;
    const place = at[field] || { start: at.query.end, end: at.query.end };
    if (!at[field]) next = inside ? `,"variables":${next}` : `&variables=${next}`;
    return { [inside ? "body" : "path"]: text.slice(0, place.start) + next + text.slice(place.end) };
  }

  // As GraphiQL and the tools that read a schema ask, so its answer is a file for them too.
  const SCHEMA_QUESTION = `query IntrospectionQuery {
  __schema {
    queryType { name }
    mutationType { name }
    subscriptionType { name }
    types { ...FullType }
    directives { name description locations args { ...InputValue } }
  }
}
fragment FullType on __Type {
  kind
  name
  description
  fields(includeDeprecated: true) {
    name
    description
    args { ...InputValue }
    type { ...TypeRef }
    isDeprecated
    deprecationReason
  }
  inputFields { ...InputValue }
  interfaces { ...TypeRef }
  enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason }
  possibleTypes { ...TypeRef }
}
fragment InputValue on __InputValue { name description type { ...TypeRef } defaultValue }
fragment TypeRef on __Type {
  kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }
}`;

  /** The question for the schema, to where a GraphQL request went. What else its URL says stays. */
  function askForSchema(path) {
    const [at, ...query] = path.split("?");
    const rest = query.join("?").split("&").filter((pair) => pair && !/^(query|variables|operationName|extensions)=/.test(pair)).join("&");
    const body = JSON.stringify({ operationName: "IntrospectionQuery", query: SCHEMA_QUESTION, variables: {} });
    const to = rest ? `${at}?${rest}` : at;
    return { method: "POST", path: to, request: { path: to, headers: [{ name: "Content-Type", value: "application/json" }], body } };
  }

  /** Draws the operations into `view`. `write` takes an edit; without it they are read only. */
  function draw(view, found, write) {
    const line = (text) => { const node = document.createElement("p"); node.textContent = text; return node; };
    found.forEach((operation, index) => {
      for (const field of ["query", "variables"]) {
        const input = document.createElement("textarea"), problem = line("");
        let text = operation[field];
        try { if (field === "variables") text = root.prettyJsonText(text); } catch (_) { /* As it is written. */ }
        const fit = () => { input.rows = Math.min(40, Math.max(3, input.value.split("\n").length + 1)); };
        input.value = text;
        input.readOnly = !write;
        input.spellcheck = false;
        input.style.width = "100%";
        input.setAttribute("aria-label", field === "query" ? `GraphQL ${operation.title}` : `Variables of ${operation.title}`);
        problem.setAttribute("role", "alert");
        fit();
        input.addEventListener("input", () => {
          fit();
          let wrong = "";
          try { write(index, field, input.value); } catch (error) {
            wrong = error instanceof SyntaxError ? "This is not JSON yet. The request keeps the variables it had." : `Not written: ${error.message}`;
          }
          input.setAttribute("aria-invalid", String(Boolean(wrong)));
          problem.textContent = wrong;
        });
        view.append(line(field === "query" ? operation.title : "Variables"), input, problem);
      }
    });
  }

  const api = { operations, edited, draw, askForSchema };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperGraphqlQuery = api;
})(typeof globalThis !== "undefined" ? globalThis : window);
