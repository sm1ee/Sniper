// The colours of code in the agent's answers, in the classes that Replay and
// HTTP have. What a body can be is coloured as it is there, by app.js. The rest
// has the one tokenizer below. Both say where a token stands in a line, and
// what the line leaves open for the next: nothing here makes markup.
(function (root) {
  "use strict";
  // One line of a minified file would be read again with each word of it.
  const LONGEST_LINE = 10000;
  const STRING = "token-js-string", COMMENT = "token-version", NAME = "token-url";
  const QUOTED = `"(?:\\\\.|[^"\\\\])*"?|'(?:\\\\.|[^'\\\\])*'?`;
  // What can go on over lines, up to where it ends.
  const ENDS = {
    "/*": /[^]*?\*\//y, "`": /(?:\\.|[^`\\])*`/y, '"': /(?:\\.|[^"\\])*"/y, "'": /[^']*'/y,
    '"""': /(?:\\.|[^\\])*?"""/y, "'''": /(?:\\.|[^\\])*?'''/y,
  };
  const C_WORDS = "break case char const continue default do double else enum false float for if int long return short static switch true void while";
  const JAVA_WORDS = " abstract boolean byte catch class extends final finally implements import instanceof interface new null package private protected public super this throw throws try var";

  // `open` is what can go on over lines, `more` the parts a language has of its
  // own. `apart`: a comment, a string or an option begins a word.
  function language({ comment, open = [], string = QUOTED, more = [], word = "[A-Za-z_]\\w*", words, folds = false, apart = false, inside }) {
    const escaped = open.map((start) => start.replace(/[*]/g, "\\$&"));
    const kinds = [
      ["", "\\\\."], [COMMENT, comment + ".*"], ["open", escaped.join("|") || "(?!)"], [STRING, string || "(?!)"],
      ...more, ["token-json-number", "\\b\\d[\\w.]*"], ["word", word],
    ];
    return {
      kinds: kinds.map(([kind]) => kind),
      pattern: new RegExp(kinds.map(([, source]) => `(${source})`).join("|"), "g"),
      words: new Set(words.split(" ")), folds, apart, inside,
    };
  }

  const SHELL = language({
    comment: "#", open: ['"', "'"], string: "", apart: true, inside: /\$(?:\{[^}]*\}|\w+|[@#?$!*])/g,
    more: [[NAME, "\\$(?:\\{[^}]*\\}|\\w+|[@#?$!*])"], ["token-method", "--?[A-Za-z][\\w-]*"]],
    word: "[\\w./~:@%+,=-]+",
    words: "if then else elif fi for while until do done case esac in function select time return exit export local readonly unset set source",
  });
  const YAML = language({
    comment: "#", apart: true, more: [["token-json-key", "[^\\s#:'\"{}\\[\\],-][^:#'\"{}\\[\\],]*(?=:(?:\\s|$))"]],
    word: "[^\\s:,{}\\[\\]]+", words: "true false null",
  });
  const SQL = language({
    comment: "--", open: ["/*"], folds: true,
    words: "add all alter and as asc begin between by case commit create default delete desc distinct drop else end exists from full group having in index inner insert into is join key left like limit not null offset on or order outer primary references returning right rollback select set table then truncate union unique update values view when where with",
  });
  const PYTHON = language({
    comment: "#", open: ['"""', "'''"], more: [["token-method", "@[\\w.]+"]],
    words: "and as assert async await break class continue def del elif else except False finally for from global if import in is lambda None nonlocal not or pass raise return True try while with yield",
  });
  const RUBY = language({
    comment: "#", more: [[NAME, "@{1,2}\\w+|\\$\\w+"]],
    words: "alias and begin break case class def do else elsif end ensure false for if in module next nil not or redo require rescue retry return self super then true undef unless until when while yield",
  });
  const PHP = language({
    comment: "(?:\\/\\/|#)", open: ["/*"], more: [[NAME, "\\$\\w+"]],
    words: C_WORDS + JAVA_WORDS + " array as echo elseif foreach fn function global include isset match namespace print require require_once trait unset use",
  });
  const GO = language({
    comment: "\\/\\/", open: ["/*", "`"],
    words: "break case chan const continue default defer else fallthrough false for func go goto if import interface map nil package range return select struct switch true type var",
  });
  // An apostrophe there also begins a lifetime.
  const RUST = language({
    comment: "\\/\\/", open: ["/*"], string: `"(?:\\\\.|[^"\\\\])*"?|'(?:\\\\.|[^'\\\\])'`,
    words: "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while",
  });
  const JAVA = language({ comment: "\\/\\/", open: ["/*"], more: [["token-method", "@\\w+"]], words: C_WORDS + JAVA_WORDS });
  // A file as it was written, whose comments and templates go over many lines.
  const SCRIPT = language({
    comment: "\\/\\/", open: ["/*", "`"], string: `"(?:\\\\.|[^"\\\\])*"|'(?:\\\\.|[^'\\\\])*'`,
    more: [["regex", "\\/(?:\\\\.|\\[(?:\\\\.|[^\\]\\\\])*\\]|[^/\\\\[*])(?:\\\\.|\\[(?:\\\\.|[^\\]\\\\])*\\]|[^/\\\\[])*\\/[a-z]*"]],
    words: "as async await break case catch class const continue debugger default delete do else enum export extends false finally for function if implements import in instanceof interface keyof let new null private protected public readonly return static super switch this throw true try typeof undefined var void while with yield",
  });
  const C = language({
    comment: "\\/\\/", open: ["/*"], more: [["token-js-keyword", "#\\s*\\w+"]],
    words: C_WORDS + " auto bool class delete extern inline namespace new nullptr private protected public signed sizeof struct template this typedef typename union unsigned using virtual volatile",
  });

  // Every token of a line, and what it leaves open.
  function read(line, of, open = null) {
    const tokens = [];
    const add = (cls, from, to) => { if (to > from) tokens.push({ cls, from, to }); };
    // Up to where what `start` opens ends, which can be on a later line.
    const goOn = (start, from, at) => {
      const end = ENDS[start];
      end.lastIndex = at;
      open = end.test(line) ? null : start;
      const to = open ? line.length : end.lastIndex;
      let next = from;
      for (const match of start === '"' && of.inside ? line.slice(from, to).matchAll(of.inside) : []) {
        add(STRING, next, from + match.index);
        next = from + match.index + match[0].length;
        add(NAME, from + match.index, next);
      }
      add(start === "/*" ? COMMENT : STRING, next, to);
      return to;
    };
    const { pattern } = of;
    pattern.lastIndex = open ? goOn(open, 0, 0) : 0;
    for (let match; !open && (match = pattern.exec(line)) !== null;) {
      const [text] = match, at = match.index, to = pattern.lastIndex;
      const kind = of.kinds[match.findIndex((part, place) => place && part !== undefined) - 1];
      if (kind === "open") pattern.lastIndex = goOn(text, at, to);
      else if (of.apart && [COMMENT, STRING, "token-method"].includes(kind) && /[^\s(;|&`]/.test(line[at - 1] || " ")) pattern.lastIndex = at + 1;
      // Elsewhere a slash divides, or ends a tag.
      else if (kind === "regex") {
        if (/(?:^|[(,=:[!&|?{;]|=>|\breturn)\s*$/.test(line.slice(0, at))) add(STRING, at, to);
        else pattern.lastIndex = at + 1;
      } else if (kind !== "word") add(kind, at, kind ? to : at);
      else if (/^\d+$/.test(text)) add("token-json-number", at, to);
      else if (of.words.has(of.folds ? text.toLowerCase() : text)) add("token-js-keyword", at, to);
    }
    return { tokens, open };
  }

  function readDiff(line) {
    const cls = /^(?:\+\+\+|---|diff|index|new file|deleted file|rename|similarity)(?: |$)/.test(line) ? COMMENT
      : line.startsWith("@@") ? NAME : line.startsWith("+") ? "token-method" : line.startsWith("-") ? "token-cookie-name" : "";
    return { tokens: cls ? [{ cls, from: 0, to: line.length }] : [], open: null };
  }

  // `open` is what is known of the message so far.
  function readHttp(line, { body }, open) {
    if (!open) {
      const target = line.startsWith("HTTP/") ? "response" : "request";
      return { tokens: body.line(line, target), open: { mode: "plain" } };
    }
    if (open.body) return { tokens: body.line(line, open.mode), open };
    if (!line.trim()) return { tokens: [], open: { ...open, body: true } };
    const [, type] = line.match(/^content-type:(.*)$/i) || [];
    return { tokens: body.line(line, "header"), open: type ? { mode: body.mode(type) } : open };
  }

  const inBody = (mode) => (line, { body }) => ({ tokens: body.line(line, mode), open: null });
  const own = (of) => (line, _, open) => read(line, of, open);
  // By the word after the fence.
  const LANGUAGES = {
    http: ["HTTP", readHttp], json: ["JSON", inBody("json")], html: ["HTML", inBody("html")], css: ["CSS", inBody("css")],
    "xml svg": ["XML", inBody("xml")], "js javascript jsx mjs": ["JavaScript", inBody("javascript")], "ts typescript tsx": ["TypeScript", inBody("javascript")],
    bash: ["Bash", own(SHELL)], zsh: ["Zsh", own(SHELL)], "sh shell console": ["Shell", own(SHELL)], "yaml yml": ["YAML", own(YAML)], sql: ["SQL", own(SQL)],
    "python py python3": ["Python", own(PYTHON)], "ruby rb": ["Ruby", own(RUBY)], php: ["PHP", own(PHP)], "go golang": ["Go", own(GO)],
    "rust rs": ["Rust", own(RUST)], java: ["Java", own(JAVA)], c: ["C", own(C)], "cpp c++": ["C++", own(C)], "diff patch": ["Diff", readDiff],
  };
  const NAMED = new Map(Object.entries(LANGUAGES).flatMap(([names, of]) => names.split(" ").map((name) => [name, of])));

  // The name of a language, and what reads a line of it: its tokens, and what is
  // open after it. Nothing for a word that is none. `body` is what app.js has:
  // the tokens of a line of a kind, and the kind a Content-Type means.
  function codeLanguage(word, body) {
    const [name, reads] = NAMED.get(word) || [];
    return reads && {
      name,
      read: (line, open) => (line.length > LONGEST_LINE ? { tokens: [], open } : reads(line, { body }, open)),
    };
  }

  // The same for a file, by the end of its name.
  function fileLanguage(name, body) {
    const end = name.replace(/ \(\d+\)$/, "").split(".").pop().toLowerCase();
    if (/^(?:[cm]?[jt]sx?|vue|svelte|astro)$/.test(end)) return { read: (line, open) => (line.length > LONGEST_LINE ? { tokens: [], open } : read(line, SCRIPT, open)) };
    return codeLanguage({ scss: "css", less: "css", sass: "css", htm: "html" }[end] || end, body);
  }

  const api = { codeLanguage, fileLanguage };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperAgentCode = api;
})(typeof window === "undefined" ? globalThis : window);
