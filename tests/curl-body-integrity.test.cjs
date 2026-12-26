const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const toasts = [];
const c = loadFunctions([
  "recordToFormat", "historyRequestExportBlockedReason", "buildRawRequest", "buildRawRequestHead",
  "renderBody", "safeDecodeBase64", "mergeHeaders", "normalizedHeaders", "headerNameEquals",
  "parseRequestForExport", "parseHeaderLineForExport", "normalizeReplayHttpVersion",
  "exportHeaderValue", "exportableHeaderCandidates", "buildUrlFromTarget",
  "normalizeRepeaterTargetInput", "authorityToTargetState", "stripIpv6Brackets",
  "normalizePortValue", "defaultHttpPortForScheme", "isDefaultPortForScheme", "joinAuthority",
  "requestToCurl", "curlHttpVersionFlag", "urlNeedsPathAsIs", "rawPathFromUrlString",
  "shellQuote", "exportableHeaders", "exportableHeadersForUrl", "isHttpPseudoHeaderName",
  "hostHeaderDiffersFromUrl", "httpRequestAuthoritiesEquivalent", "normalizeHttpRequestAuthority",
  "requestToPython", "requestToFetch", "fetchExportBlockedReason", "requestFormatExportBlockedReason", "requestToPowerShell",
  "parseCurlCommand", "splitShellWords", "decodeAnsiCStringEscape",
  "encodeCurlDataUrlencode", "curlDataBinaryBodyIsPlainText", "appendCurlGetQuery",
], {
  URL, TextEncoder, TextDecoder,
  showToast: (...args) => toasts.push(args),
  HTTP_METHOD_TOKEN_RE: /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/,
});

const multipart = '--boundary\r\nContent-Disposition: form-data; name="field"\r\n\r\nvalue\r\n--boundary--\r\n';
const bodyCases = [
  ["CRLF multipart", multipart],
  ["mixed line endings and blank lines", "\r\nfirst\n\r\nlast\r\n\r\n"],
  ["trailing carriage return", "first\r\nlast\r"],
  ["literal shell characters", "C:\\temp\\file\r\n'quoted' \\n $value `literal`\\\nnext"],
  ["Unicode and whitespace", "\t한글 🦊\r\n  \n\t"],
  ["explicit empty body", ""],
];

for (const [name, body] of bodyCases) {
  for (const [style, newline] of [["LF", "\n"], ["CRLF", "\r\n"]]) {
    test(`${style} request headers preserve ${name} on export`, () => {
      const raw = ["POST /upload HTTP/1.1", "Host: example.com", "Content-Type: text/plain", "", body].join(newline);
      const parsed = c.parseRequestForExport(raw, "https", "example.com", "");
      assert.equal(parsed.body, body);
      assert.equal(parsed.bodyProvided, true);
      const imported = c.parseCurlCommand(c.requestToCurl(parsed));
      assert.ok(imported && !imported.error);
      assert.equal(imported.body, body);
      assert.equal(imported.method, "POST");
      assert.equal(imported.path, "/upload");
      if (!body) assert.ok(c.requestToCurl(parsed).includes("--data-raw ''"));
      assert.ok(c.requestToPython(parsed).includes(`data = ${JSON.stringify(body)}`));
      assert.ok(c.requestToFetch(parsed).includes(`body: ${JSON.stringify(body)}`));
      const text = `'${body.replace(/'/g, "''")}'`;
      assert.ok(c.requestToPowerShell(parsed).endsWith(
        `-Body ${/[^\x00-\x7f]/.test(body) ? `([Text.Encoding]::UTF8.GetBytes(${text}))` : text}`));
    });
  }
}

test("history cURL export keeps multipart bytes after LF headers and removes stale Content-Length", () => {
  const record = {
    kind: "http", method: "POST", scheme: "https", host: "example.com", path: "/upload", http_version: "HTTP/1.1",
    request: {
      headers: [
        { name: "content-type", value: "multipart/form-data; boundary=boundary" },
        { name: "content-length", value: String(Buffer.byteLength(multipart)) },
      ],
      body_preview: multipart, body_encoding: "utf8", body_size: Buffer.byteLength(multipart), preview_truncated: false,
    },
  };
  assert.ok(c.buildRawRequest(record).endsWith(multipart));
  const exported = c.recordToFormat(record, "curl");
  const imported = c.parseCurlCommand(exported);
  assert.equal(imported.body, multipart);
  assert.equal(Buffer.byteLength(imported.body), 81);
  assert.doesNotMatch(exported, /content-length/i);
  assert.match(exported, /multipart\/form-data; boundary=boundary/);
});

test("export still recognizes a missing blank separator without changing body bytes", () => {
  const body = '{"first":1,\r\n"second":2}\r\n';
  // No trailing blank line: a blank line would be the explicit separator.
  const raw = `POST / HTTP/1.1\r\nHost: example.com\r\n${body.slice(0, -2)}`;
  const parsed = c.parseRequestForExport(raw, "https", "", "");
  assert.equal(parsed.body, body.slice(0, -2));
  assert.equal(parsed.headers.length, 1);
  assert.equal(parsed.url, "https://example.com/");
});

test("export distinguishes missing and explicitly empty bodies with either header newline", () => {
  for (const newline of ["\n", "\r\n"]) {
    const raw = ["POST / HTTP/1.1", "Host: example.com"].join(newline);
    assert.equal(c.parseRequestForExport(raw, "https", "", "").bodyProvided, false);
    assert.equal(c.parseRequestForExport(raw + newline + newline, "https", "", "").bodyProvided, true);
  }
});

// A raw request that is pasted ends with a blank line. The copy sent
// Content-Length: 0 for it, and Send does not.
test("the blank line at the end of a GET is no body", () => {
  for (const method of ["GET", "HEAD", "DELETE", "OPTIONS"]) {
    const raw = `${method} / HTTP/1.1\r\nHost: example.com\r\n\r\n`;
    assert.doesNotMatch(c.requestToCurl(c.parseRequestForExport(raw, "https", "", "")), /--data-raw|Content-Type/, method);
    assert.match(c.requestToCurl(c.parseRequestForExport(`${raw}a=1`, "https", "", "")), /--data-raw 'a=1'/, method);
  }
});

const shellCases = [
  ["single-quoted backslashes", "'C:\\temp\\file'", "C:\\temp\\file"],
  ["single-quoted backslash newline", "'line one\\\nline two'", "line one\\\nline two"],
  ["single-quoted backslash CRLF", "'line one\\\r\nline two'", "line one\\\r\nline two"],
  ["single-quoted spaced backslash newline", "'line one\\ \t\nline two'", "line one\\ \t\nline two"],
  ["double-quoted ordinary backslashes", '"C:\\temp\\file\\q"', "C:\\temp\\file\\q"],
  ["double-quoted shell escapes", '"a\\$b\\`c\\"d\\\\e"', 'a$b`c"d\\e'],
  ["double-quoted continuation", '"first\\\nsecond"', "firstsecond"],
  ["unquoted continuation", "first\\\nsecond", "firstsecond"],
  ["double-quoted literal CRLF", '"first\\\r\nsecond"', "first\\\r\nsecond"],
  ["double-quoted spaced backslash newline", '"first\\ \nsecond"', "first\\ \nsecond"],
  ["escaped trailing space", "last\\ ", "last "],
  ["adjacent quoting", "first' second'\" third\"\\ fourth", "first second third fourth"],
  ["shellQuote apostrophe", "'can'\\''t'", "can't"],
  ["ANSI-C known escapes", "$'first\\r\\n\\t\\x41\\u0042\\101'", "first\r\n\tABA"],
  ["ANSI-C literal backslash newline", "$'first\\\nsecond'", "first\\\nsecond"],
  ["ANSI-C unknown escape", "$'C:\\path'", "C:\\path"],
];

for (const [name, word, expected] of shellCases) {
  test(`cURL import preserves ${name}`, () => {
    assert.deepEqual(Array.from(c.splitShellWords(word)), [expected]);
    const parsed = c.parseCurlCommand(`curl 'https://example.com/path' --data-raw ${word}`);
    assert.ok(parsed && !parsed.error);
    assert.equal(parsed.body, expected);
    assert.equal(parsed.requestText.slice(parsed.requestText.indexOf("\n\n") + 2), expected);
  });
}

// What a shell that does not know $'...' makes of a command line: its
// commands, each a list of words. dash, the /bin/sh of Debian and Ubuntu, is
// such a shell: to it the `$` is a character of the word and the quote after
// it opens plain '...', where a backslash escapes nothing.
function posixCommands(input) {
  const commands = [[]];
  let word = null;
  const endWord = () => {
    if (word !== null) commands.at(-1).push(word);
    word = null;
  };
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === "'") {
      const close = input.indexOf("'", i + 1);
      assert.notEqual(close, -1, "a quote is left open");
      word = (word ?? "") + input.slice(i + 1, close);
      i = close;
    } else if (ch === "\\" && i + 1 < input.length) {
      if (input[i + 1] === "\n") i += 1;
      else word = (word ?? "") + input[++i];
    } else if (ch === "#" && word === null) {
      while (i + 1 < input.length && input[i + 1] !== "\n") i += 1;
    } else if (";&|<>()\n".includes(ch)) {
      endWord();
      commands.push([]);
    } else if (ch === " " || ch === "\t") {
      endWord();
    } else {
      assert.ok(ch !== '"' && ch !== "`", "nothing of a value may be outside '...'");
      word = (word ?? "") + ch;
    }
  }
  endWord();
  return commands.filter(words => words.length);
}

test("a body with a control byte and a quote stays one word in a shell without ANSI-C quoting", () => {
  const body = "x\r'; id #";
  const raw = `POST /upload HTTP/1.1\nHost: example.com\nContent-Type: text/plain\n\n${body}`;
  const exported = c.requestToCurl(c.parseRequestForExport(raw, "https", "example.com", ""));
  const words = Array.from(c.splitShellWords(exported));
  assert.deepEqual(words, ["curl", "-X", "POST", "--http1.1", "-H", "Content-Type: text/plain", "--data-raw", body, "https://example.com/upload"]);
  const commands = posixCommands(exported);
  assert.equal(commands.length, 1);
  assert.equal(commands[0].length, words.length);
});

test("no short value ends its own quoting, with or without ANSI-C quoting", () => {
  const alphabet = ["'", "\\", "\r", "\x01", "\n", ";", "$", " ", "x"];
  let values = [""];
  for (let length = 0; length <= 4; length++) {
    for (const value of values) {
      const line = `curl --data-raw ${c.shellQuote(value)} 'https://example.com/'`;
      assert.deepEqual(Array.from(c.splitShellWords(line)), ["curl", "--data-raw", value, "https://example.com/"], JSON.stringify(value));
      const commands = posixCommands(line);
      assert.equal(commands.length, 1, JSON.stringify(value));
      assert.equal(commands[0].length, 4, JSON.stringify(value));
      // Without a control byte the two kinds of shell read the same value.
      if (!/[\r\x01]/.test(value)) assert.equal(commands[0][2], value);
    }
    values = values.flatMap(value => alphabet.map(ch => value + ch));
  }
});

// PowerShell reads the ASCII quote and four typographic ones as the quote of
// a '...' string, and two of them in a row inside it as the second of them.
// The characters are built here so that no editor can swap one for another.
const powerShellQuotes = ["'", ...String.fromCharCode(0x2018, 0x2019, 0x201a, 0x201b)];
function powerShellStrings(command) {
  const isQuote = index => index < command.length && powerShellQuotes.includes(command[index]);
  const strings = [];
  let outside = "";
  for (let i = 0; i < command.length; i++) {
    if (!isQuote(i)) {
      outside += command[i];
      continue;
    }
    let value = "";
    for (i += 1; ; i++) {
      assert.ok(i < command.length, "a string is left open");
      if (!isQuote(i)) value += command[i];
      else if (isQuote(i + 1)) value += command[++i];
      else break;
    }
    strings.push(value);
  }
  return { strings, outside };
}

for (const q of powerShellQuotes) {
  test(`PowerShell export keeps U+${q.charCodeAt(0).toString(16).padStart(4, "0")} inside its string`, () => {
    const raw = `POST /p${q}?k=${q} HTTP/1.1\nHost: example.com\nX-${q}: v${q}\n\nb${q}; calc; ${q}`;
    const parsed = c.parseRequestForExport(raw, "https", "example.com", "");
    const { strings, outside } = powerShellStrings(c.requestToPowerShell(parsed));
    assert.deepEqual(strings, [`https://example.com/p${q}?k=${q}`, "POST", `X-${q}`, `v${q}`, `b${q}; calc; ${q}`]);
    const body = q === "'" ? "" : "([Text.Encoding]::UTF8.GetBytes())";
    assert.equal(outside, `Invoke-WebRequest -Uri  \`\n  -Method  \`\n  -Headers @{=} \`\n  -Body ${body}`);
  });
}

test("continuations join command, option and URL tokens without creating empty arguments", () => {
  const parsed = c.parseCurlCommand("cu\\\nrl \\\n--data-\\\nraw 'body' \\\n'https://example.com/path'");
  assert.ok(parsed && !parsed.error);
  assert.equal(parsed.body, "body");
  assert.equal(parsed.path, "/path");
  assert.deepEqual(Array.from(c.splitShellWords("\\\n")), []);
  assert.deepEqual(Array.from(c.splitShellWords("first\\ \nsecond")), ["first ", "second"]);
});

test("quoted empty words and malformed quotes keep their existing contracts", () => {
  assert.deepEqual(Array.from(c.splitShellWords("one '' \"\" $'' two")), ["one", "", "", "", "two"]);
  for (const input of ["'missing", '"missing', "$'missing"]) {
    assert.deepEqual(Array.from(c.splitShellWords(input)), []);
    assert.equal(c.parseCurlCommand(`curl https://example.com --data-raw ${input}`), null);
  }
});

for (const option of ["-d", "--data", "--data-raw", "--data-binary", "--data-urlencode", "--json"]) {
  test(`${option} distinguishes an empty body argument from a missing argument`, () => {
    for (const quoted of ["''", '\"\"', "$''"]) {
      for (const command of [
        `curl https://example.com/upload ${option} ${quoted}`,
        `curl ${option} ${quoted} https://example.com/upload`,
      ]) {
        const parsed = c.parseCurlCommand(command);
        assert.ok(parsed && !parsed.error);
        assert.equal(parsed.method, "POST");
        assert.equal(parsed.body, "");
        assert.ok(parsed.requestText.endsWith("\n\n"));
        const headers = Array.from(parsed.headers, header => [header.name, header.value]);
        assert.ok(headers.some(([name, value]) => name === "Content-Type"
          && value === (option === "--json" ? "application/json" : "application/x-www-form-urlencoded")));
      }
    }
    assert.match(c.parseCurlCommand(`curl https://example.com ${option}`).error, /requires a value/);
  });
}

test("empty body arguments retain explicit methods and multi-part concatenation", () => {
  assert.equal(c.parseCurlCommand("curl https://example.com -X PUT --data-raw ''").method, "PUT");
  assert.equal(c.parseCurlCommand("curl https://example.com --get --data-raw ''").method, "GET");
  assert.equal(c.parseCurlCommand("curl https://example.com --data-raw '' --data-raw value --data-raw ''").body, "value&");
});

test("empty and missing non-body option values remain rejected", () => {
  for (const option of ["-X", "--request", "-H", "--header", "--url"]) {
    for (const value of ["", " ''"]) {
      assert.match(c.parseCurlCommand(`curl https://example.com ${option}${value}`).error, /requires a value/);
    }
  }
});

test("shell syntax is imported as text without evaluating substitutions", () => {
  const body = '$HOME $(printf unsafe) `printf unsafe`; <literal> *';
  const parsed = c.parseCurlCommand(`curl https://example.com --data-raw '${body}'`);
  assert.equal(parsed.body, body);
  assert.deepEqual(Array.from(c.splitShellWords('"$HOME $(printf unsafe) `printf unsafe`"')), ['$HOME $(printf unsafe) `printf unsafe`']);
});

test("unsupported cURL body sources and captured binary or truncated bodies stay blocked", () => {
  for (const option of ["--data @fixture.txt", "--data-binary @fixture.txt", "--data-urlencode @fixture.txt"]) {
    assert.ok(c.parseCurlCommand(`curl https://example.com ${option}`).error);
  }
  assert.ok(c.parseCurlCommand("curl https://example.com --data-binary $'\\x01'").error);
  assert.equal(c.parseCurlCommand("curl https://example.com --data-raw '@literal'").body, "@literal");
  for (const request of [
    { body_preview: "AQ==", body_encoding: "base64" },
    { body_preview: "partial", body_encoding: "utf8", preview_truncated: true },
  ]) {
    assert.equal(c.recordToFormat({ request }, "curl"), "");
  }
  assert.equal(toasts.length, 2);
});
