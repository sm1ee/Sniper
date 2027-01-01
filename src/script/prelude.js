// Runs before the code of the person and makes what that has: the messages and
// the helpers. `native` is what Sniper does for it (src/script.rs). An error from
// here is told with the line of the person's code that led to it.
(function (native) {
  "use strict";
  const fail = (why) => {
    throw new TypeError(why);
  };
  const isBytes = (data) => ArrayBuffer.isView(data) || data instanceof ArrayBuffer;
  const textOf = (data) => String(data).toWellFormed();
  const bytesOf = (data) => {
    if (data instanceof Uint8Array) return data;
    if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    if (data instanceof ArrayBuffer) return new Uint8Array(data);
    if (typeof data === "string" || typeof data === "number") return native.encode(textOf(data));
    return fail("This takes a text or a Uint8Array, and got " + (data === null ? "null" : typeof data));
  };
  const give = (bytes, as) => {
    if (as === "bytes") return bytes;
    if (as === "text") return native.text(bytes);
    if (as === "hex") return native.hex(bytes);
    if (as === "base64") return native.base64(bytes, false);
    return fail('as is "hex", "base64", "bytes" or "text"');
  };

  // A body as it is written: bytes, or a text.
  const bodyFrom = (data) => {
    if (isBytes(data)) return bytesOf(data);
    if (typeof data === "string" || data instanceof URLSearchParams) return textOf(data);
    return fail("body is a text or a Uint8Array: JSON.stringify makes a text of an object");
  };

  // A header is [name, value, place]: its place in the message that came, or -1
  // for one that the script wrote.
  const header = (name, value) => {
    name = textOf(name);
    if (value === null || value === undefined) fail(`The header ${name} was set to ${value}`);
    value = textOf(value);
    if (!native.isHeader(name, value)) fail(`This cannot be a header: ${name}: ${value}`);
    return [name, value, -1];
  };
  const headersFrom = (given) => {
    if (given === null || given === undefined) return [];
    if (typeof given !== "object") fail("headers is an object with names and values");
    const pairs = typeof given[Symbol.iterator] === "function" ? [...given] : Object.entries(given);
    return pairs.flatMap(([name, value]) => [value].flat().map((one) => header(name, one)));
  };
  const headersOf = (list, toWrite) => {
    const named = (name) => {
      const low = String(name).toLowerCase();
      return (it) => it[0].toLowerCase() === low;
    };
    const own = {
      add(name, value) {
        toWrite();
        list.push(header(name, value));
      },
      all: (name) => list.filter(named(name)).map((it) => it[1]),
    };
    return new Proxy(
      {},
      {
        get(_, key) {
          if (key === Symbol.iterator) return () => list.map((it) => it.slice(0, 2)).values();
          if (typeof key === "symbol") return undefined;
          if (Object.hasOwn(own, key)) return own[key];
          return list.find(named(key))?.[1] ?? null;
        },
        set(_, key, value) {
          toWrite();
          const at = list.findIndex(named(key));
          const wrote = header(at < 0 ? key : list[at][0], value);
          if (at < 0) list.push(wrote);
          else if (list[at][1] !== wrote[1]) list[at] = wrote;
          return true;
        },
        has: (_, key) => typeof key === "string" && list.some(named(key)),
        deleteProperty(_, key) {
          toWrite();
          const others = list.filter((it) => !named(key)(it));
          list.splice(0, list.length, ...others);
          return true;
        },
        ownKeys: () => list.map((it) => it[0]).filter((name, at, all) => all.findIndex((one) => one.toLowerCase() === name.toLowerCase()) === at),
        getOwnPropertyDescriptor: (_, key) => {
          const value = typeof key === "string" ? list.find(named(key))?.[1] : undefined;
          return value === undefined ? undefined : { value, writable: true, enumerable: true, configurable: true };
        },
      },
    );
  };

  // What a message is to the script, and what came of it in `outcome`. A body is
  // read when the script asks for it: most ask for a header alone.
  const messageOf = (what, given, isReadOnly) => {
    const { call, lacks, fields, fixed } = given;
    const list = given.names.map((name, at) => [name, given.values[at], at]);
    const toWrite = () => isReadOnly && fail(`${what} was sent already: it is read only here`);
    const came = (asText) => (lacks ? fail(lacks) : native.came(call, what === "response", asText));
    let headers = headersOf(list, toWrite);
    let text = null;
    let bytes = null;
    const readText = () => (bytes ? native.text(bytes) : (text ??= came(true)));
    const message = {
      get headers() {
        return headers;
      },
      set headers(given) {
        toWrite();
        list.splice(0, list.length, ...headersFrom(given));
      },
      get body() {
        return readText();
      },
      set body(data) {
        toWrite();
        data = bodyFrom(data);
        if (isBytes(data)) {
          bytes = data;
          return;
        }
        // One that is no text stays whole where nothing was replaced in it.
        if ((bytes || text !== null) && data === readText()) return;
        [text, bytes, outcome.hasText] = [data, null, true];
      },
    };
    Object.defineProperty(message, "bytes", {
      // Not of the text that was read: bytes that are no text are lost in it.
      get: () => (bytes ??= outcome.hasText ? bytesOf(text) : came(false)),
      set(data) {
        toWrite();
        bytes = isBytes(data) ? bytesOf(data) : fail("bytes is a Uint8Array");
      },
    });
    for (const key of Object.keys(fixed)) {
      const set = () => fail(`${what}.${key} cannot be set: a script never moves a request to another server`);
      Object.defineProperty(message, key, { get: () => fixed[key], set, enumerable: true });
    }
    for (const key of Object.keys(fields)) {
      const set = (value) => {
        toWrite();
        fields[key] = checked[key](value);
      };
      Object.defineProperty(message, key, { get: () => fields[key], set, enumerable: true });
    }
    const outcome = {
      hasText: false,
      given: () => ({
        ...fields,
        names: list.map((it) => it[0]),
        values: list.map((it) => it[1]),
        places: list.map((it) => it[2]),
        body: bytes ?? (outcome.hasText ? text : null),
      }),
    };
    // One that is written wrong would do nothing, and nobody would see why.
    const set = (_, key, value) => {
      if (!(key in message)) fail(`${what} has no ${String(key)}`);
      message[key] = value;
      return true;
    };
    outcome.message = new Proxy(message, { set });
    return outcome;
  };
  const checked = {
    method: (value) => (native.isMethod(textOf(value)) ? textOf(value) : fail("This is no method: " + value)),
    path(value) {
      value = textOf(value);
      if (!/^\/|^\*$/.test(value)) fail("path begins with a /");
      return /[\0-\x1f\x7f]/.test(value) ? fail("path has a line break or another control character") : value;
    },
    status: (value) => (Number.isInteger(value) && value >= 200 && value <= 999 ? value : fail("status is a number from 200 to 999")),
  };

  class Reply {
    constructor({ status = 200, headers = {}, body = "" } = {}) {
      const list = headersFrom(headers);
      this.given = {
        status: checked.status(status),
        names: list.map((it) => it[0]),
        values: list.map((it) => it[1]),
        places: list.map((it) => it[2]),
        body: bodyFrom(body),
      };
    }
  }
  class Drop {}

  const shown = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Uint8Array) return `Uint8Array(${value.length}) ${native.hex(value.subarray(0, 64))}`;
    if (typeof value !== "object" || value === null || value instanceof Error) return String(value);
    try {
      return JSON.stringify(value) ?? String(value);
    } catch {
      return Object.prototype.toString.call(value);
    }
  };
  const log = (...values) => native.log(textOf(values.map(shown).join(" ")));

  class URLSearchParams {
    #pairs;
    constructor(given = "") {
      if (typeof given === "string") this.#pairs = native.readForm(textOf(given.replace(/^\?/, "")));
      else {
        const pairs = typeof given?.[Symbol.iterator] === "function" ? [...given] : Object.entries(given ?? {});
        this.#pairs = pairs.map(([name, value]) => [textOf(name), textOf(value)]);
      }
    }
    get size() {
      return this.#pairs.length;
    }
    append(name, value) {
      this.#pairs.push([textOf(name), textOf(value)]);
    }
    delete(name, value) {
      this.#pairs = this.#pairs.filter((it) => it[0] !== String(name) || (value !== undefined && it[1] !== String(value)));
    }
    get(name) {
      return this.#pairs.find((it) => it[0] === String(name))?.[1] ?? null;
    }
    getAll(name) {
      return this.#pairs.filter((it) => it[0] === String(name)).map((it) => it[1]);
    }
    has(name, value) {
      return this.#pairs.some((it) => it[0] === String(name) && (value === undefined || it[1] === String(value)));
    }
    set(name, value) {
      const at = this.#pairs.findIndex((it) => it[0] === String(name));
      if (at < 0) return this.append(name, value);
      this.#pairs = this.#pairs.filter((it, place) => place <= at || it[0] !== String(name));
      this.#pairs[at] = [this.#pairs[at][0], textOf(value)];
    }
    sort() {
      this.#pairs.sort((one, other) => (one[0] < other[0] ? -1 : one[0] > other[0] ? 1 : 0));
    }
    forEach(each, self) {
      for (const [name, value] of this) each.call(self, value, name, this);
    }
    entries() {
      return this.#pairs.map((it) => [...it]).values();
    }
    keys() {
      return this.#pairs.map((it) => it[0]).values();
    }
    values() {
      return this.#pairs.map((it) => it[1]).values();
    }
    [Symbol.iterator]() {
      return this.entries();
    }
    toString() {
      return native.writeForm(this.#pairs.flat());
    }
  }

  const has = { URLSearchParams, console: { log, info: log, warn: log, error: log, debug: log } };
  for (const name of ["md5", "sha1", "sha256", "sha512"]) {
    has[name] = (data, as = "hex") => give(native.hash(name, bytesOf(data)), as);
    if (name === "md5") continue;
    has["hmacSha" + name.slice(3)] = (key, data, as = "hex") => give(native.hmac(name, bytesOf(key), bytesOf(data)), as);
  }
  const aes = (encrypts, { mode = "cbc", key, iv = "", data, as }, usual) =>
    give(native.aes(encrypts, String(mode).toLowerCase(), bytesOf(key), bytesOf(iv), bytesOf(data)), as ?? usual);
  Object.assign(has, {
    aesEncrypt: (given) => aes(true, given, "hex"),
    aesDecrypt: (given) => aes(false, given, "text"),
    base64Encode: (data) => native.base64(bytesOf(data), false),
    base64UrlEncode: (data) => native.base64(bytesOf(data), true),
    base64Decode: (text) => native.fromBase64(textOf(text)),
    base64UrlDecode: (text) => native.fromBase64(textOf(text)),
    hexEncode: (data) => native.hex(bytesOf(data)),
    hexDecode: (text) => native.fromHex(textOf(text)),
    toBytes: bytesOf,
    toText: (data) => native.text(bytesOf(data)),
    btoa: (text) => native.base64(Uint8Array.from(String(text), (letter) => (letter.charCodeAt(0) < 256 ? letter.charCodeAt(0) : fail("btoa takes one byte for a letter: base64Encode takes any text"))), false),
    atob: (text) => Array.from(native.fromBase64(textOf(text)), (byte) => String.fromCharCode(byte)).join(""),
    uuid: native.uuid,
    reply: (given) => new Reply(given),
    drop: () => new Drop(),
  });
  for (const name of Object.keys(has)) {
    Object.defineProperty(globalThis, name, { value: has[name], writable: true, configurable: true });
  }
  // What was decoded is a text wherever one is asked for: JSON.parse(base64Decode(…)).
  Object.defineProperty(Uint8Array.prototype, "toString", {
    value() {
      return native.text(this);
    },
    writable: true,
    configurable: true,
  });

  return (run, request, response) => {
    const sent = messageOf("request", request, !!response);
    const going = response ? messageOf("response", response, false) : sent;
    const gave = response ? run(going.message, sent.message) : run(sent.message);
    if (gave instanceof Reply || gave instanceof Drop) {
      if (response) fail("reply() and drop() are for onRequest");
      return { answer: gave instanceof Reply ? "reply" : "drop", ...gave.given };
    }
    if (gave instanceof Promise) fail("The function cannot be async: nothing here takes its time");
    if (typeof gave === "object" && gave !== null && gave !== going.message) {
      fail("Return reply({ … }), drop() or nothing");
    }
    return { answer: null, ...going.given() };
  };
});
