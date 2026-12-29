/* Draft-local setup helpers. The existing editor parser owns HTTP validation;
   this module never sends requests or reads retained traffic. */
(function (root) {
  "use strict";

  const MARKER = "$payload$";
  // A position is `§original§`, as Burp marks one, or `$payload$`, whose
  // original is empty; src/fuzzer.rs reads the same two forms.
  const POSITION = /\$payload\$|§([^§]*)§/g;
  const positions = value => [...String(value).matchAll(POSITION)];
  const limits = Object.freeze({
    payloads: 10000,
    payloadBytes: 64 * 1024,
    totalPayloadBytes: 4 * 1024 * 1024,
    markers: 128,
    expandedRequestBytes: 4 * 1024 * 1024,
    candidates: 128,
    requests: 50000,
    concurrency: 16,
    samples: 3,
    sampleBytes: 128 * 1024,
  });
  const encoder = new TextEncoder();
  const bytes = value => encoder.encode(value).length;
  const presets = Object.freeze([
    Object.freeze({ id: "text-boundaries", label: "Text boundaries", payloads: Object.freeze(["", " ", "a", "A", "0", "é", "😀", "a".repeat(256)]) }),
    Object.freeze({ id: "number-boundaries", label: "Number boundaries", payloads: Object.freeze(["", "-1", "0", "1", "127", "128", "255", "256", "2147483647", "2147483648"]) }),
  ]);

  function payloadLines(text) {
    const normalized = String(text ?? "").replace(/\r\n/g, "\n").replace(/\r/g, "\n");
    if (normalized.length === 0) return [];
    const lines = normalized.split("\n");
    if (lines.length > 1 && lines[lines.length - 1] === "") lines.pop();
    return lines;
  }

  function payloadText(payloads) {
    if (!Array.isArray(payloads) || payloads.some(value => typeof value !== "string" || /[\r\n]/.test(value))) {
      throw new Error("The payload editor needs one single-line string per payload.");
    }
    if (!payloads.length) return "";
    // A final newline is an editor delimiter, not an additional empty payload.
    return payloads.join("\n") + (payloads[payloads.length - 1] === "" ? "\n" : "");
  }

  // Pitchfork's lists are parted by this line in the draft's text, as in
  // src/fuzzer.rs. The other ways to attack have the first list.
  const NEXT_LIST = "§ next position §";
  const DIVIDER = `\n${NEXT_LIST}\n`;
  const payloadLists = text => String(text ?? "").split(DIVIDER);

  /** The draft's text with another list in place `at`. */
  function withPayloadList(text, at, list) {
    const lists = payloadLists(text);
    while (lists.length < at) lists.push("");
    lists[at] = list;
    return lists.join(DIVIDER);
  }

  function validatePayloads(input) {
    if (!Array.isArray(input) || input.some(value => typeof value !== "string")) {
      return { valid: false, errors: ["Payloads must be a list of strings."], count: 0, totalBytes: 0, maxPayloadBytes: 0, payloads: [] };
    }
    // src/fuzzer.rs strips exactly one trailing CR, including API-supplied lists.
    const payloads = input.map(value => value.endsWith("\r") ? value.slice(0, -1) : value);
    const errors = [];
    if (!payloads.length) errors.push("Fuzzer needs at least one payload.");
    if (payloads.length > limits.payloads) errors.push(`Fuzzer payload count cannot exceed ${limits.payloads}.`);
    let totalBytes = 0, maxPayloadBytes = 0, oversizedIndex = -1;
    for (let index = 0; index < payloads.length; index += 1) {
      const size = bytes(payloads[index]);
      totalBytes += size;
      maxPayloadBytes = Math.max(maxPayloadBytes, size);
      if (size > limits.payloadBytes && oversizedIndex === -1) oversizedIndex = index;
    }
    if (oversizedIndex !== -1) errors.push(`Payloads line ${oversizedIndex + 1} exceeds ${limits.payloadBytes / 1024} KiB (${limits.payloadBytes} bytes). Shorten this line.`);
    if (totalBytes > limits.totalPayloadBytes) errors.push(`Fuzzer payloads cannot exceed ${limits.totalPayloadBytes} total bytes.`);
    return { valid: !errors.length, errors, count: payloads.length, totalBytes, maxPayloadBytes, payloads };
  }

  function rangeInteger(value) {
    if ((typeof value !== "number" && typeof value !== "string")
      || (typeof value === "string" && !/^[+-]?\d+$/.test(value.trim()))
      || !Number.isSafeInteger(Number(value))) {
      throw new Error("Range start, end, and step must be safe whole numbers.");
    }
    return BigInt(Number(value));
  }

  function numericRange(start, end, step = 1) {
    const first = rangeInteger(start), last = rangeInteger(end), stride = rangeInteger(step);
    if (stride === 0n) throw new Error("Range step must not be zero.");
    if ((first < last && stride < 0n) || (first > last && stride > 0n)) {
      throw new Error("Range step must move from start toward end.");
    }
    const count = (last - first) / stride + 1n;
    if (count > BigInt(limits.payloads)) throw new Error(`Range cannot exceed ${limits.payloads} payloads.`);
    // `0000` through `9999`: a code of four digits has its zeros.
    const written = [start, end].map(value => String(value).trim());
    const width = written.some(value => /^0\d/.test(value)) ? Math.max(...written.map(value => value.length)) : 0;
    return Array.from({ length: Number(count) }, (_, index) => String(first + BigInt(index) * stride).padStart(width, "0"));
  }

  function credentialName(name) {
    // This is a conservative suggestion filter, not a claim to detect secrets.
    // Do not decode names: both labels and positions describe the literal draft.
    return /(?:auth|password|passwd|pwd|secret|token|cookie|session|credential|api[-_]?key|access[-_]?key|private[-_]?key|csrf|xsrf)/i.test(name)
      || /^(?:key|sid|jwt)$/i.test(name);
  }

  function addValueCandidates(raw, start, end, kind, output) {
    const occurrences = new Map();
    let cursor = start;
    while (cursor < end && output.length < limits.candidates) {
      const ampersand = raw.indexOf("&", cursor);
      const fieldEnd = ampersand === -1 || ampersand > end ? end : ampersand;
      const equals = raw.indexOf("=", cursor);
      if (equals >= cursor && equals < fieldEnd) {
        const name = raw.slice(cursor, equals);
        const ordinal = (occurrences.get(name) || 0) + 1;
        occurrences.set(name, ordinal);
        if (!credentialName(name) && !positions(raw.slice(equals + 1, fieldEnd)).length) {
          const shortName = name.length > 80 ? `${name.slice(0, 80)}…` : name;
          output.push({ kind, label: `${kind === "query" ? "Query" : "Form"}: ${shortName || "(unnamed)"} (${ordinal})`, start: equals + 1, end: fieldEnd });
        }
      }
      if (fieldEnd === end) break;
      cursor = fieldEnd + 1;
    }
  }

  // The target may hold spaces, as the request is sent as it is written.
  const REQUEST_LINE = /^(\S+[ \t]+)(\S.*?)(?:[ \t]+HTTP\/[\d.]+)?$/i;

  function candidates(raw, { bodyEncoding = "utf8", previewTruncated = false } = {}) {
    raw = String(raw ?? "");
    const output = [];
    // Caller must first validate with parseEditableRawRequest. This scanner only
    // locates spans in the original string; it does not construct an HTTP model.
    const firstLineEnd = raw.search(/[\r\n]/);
    const firstLine = raw.slice(0, firstLineEnd === -1 ? raw.length : firstLineEnd);
    const [, before, target] = REQUEST_LINE.exec(firstLine) || [];
    if (target) {
      const targetStart = before.length;
      const question = target.indexOf("?");
      const fragment = target.indexOf("#");
      if (question !== -1 && (fragment === -1 || question < fragment)) {
        addValueCandidates(raw, targetStart + question + 1, targetStart + (fragment === -1 ? target.length : fragment), "query", output);
      }
    }
    const boundary = /\r?\n\r?\n/.exec(raw);
    if (!boundary || bodyEncoding !== "utf8" || previewTruncated) return output;
    const head = raw.slice(0, boundary.index);
    const contentTypes = [...head.matchAll(/(?:^|\r?\n)content-type[\t ]*:[\t ]*([^\r\n]*)/gi)];
    if (contentTypes.length !== 1 || !/^application\/x-www-form-urlencoded(?:\s*;|\s*$)/i.test(contentTypes[0][1])) return output;
    if (/(?:^|\r?\n)content-encoding[\t ]*:[\t ]*(?!identity[\t ]*(?:\r?$))\S/im.test(head)) return output;
    const bodyStart = boundary.index + boundary[0].length;
    if (/[\u0000-\u001f\u007f\ufffd]/.test(raw.slice(bodyStart))) return output;
    addValueCandidates(raw, bodyStart, raw.length, "form", output);
    return output;
  }

  function replaceSelection(raw, start, end) {
    raw = String(raw ?? "");
    if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || end < start || end > raw.length) {
      throw new Error("Select a value in the current request draft.");
    }
    const splitsCharacter = offset => offset > 0 && offset < raw.length
      && /[\uD800-\uDBFF]/.test(raw[offset - 1]) && /[\uDC00-\uDFFF]/.test(raw[offset]);
    if (splitsCharacter(start) || splitsCharacter(end)) throw new Error("Select a complete character.");
    const splitsLineBreak = offset => raw[offset - 1] === "\r" && raw[offset] === "\n";
    if (splitsLineBreak(start) || splitsLineBreak(end)) throw new Error("Select a value without splitting a line break.");
    for (const found of positions(raw)) {
      const index = found.index, after = index + found[0].length;
      if ((start < after && end > index) || (start === end && start > index && start < after)) {
        throw new Error("Selection overlaps a marked position. Select an unmarked value.");
      }
    }
    if (raw.slice(start, end).includes("§")) throw new Error("Select a value without §.");
    // The original stays between the marks: Sniper sends it while another
    // position takes the payload.
    const next = `${raw.slice(0, start)}§${raw.slice(start, end)}§${raw.slice(end)}`;
    const added = positions(next);
    if (!added.some(found => found.index === start && found[0].length === end - start + 2)
      || added.length !== positions(raw).length + 1) {
      throw new Error("An unmatched § would change this position. Remove it before adding markers.");
    }
    return next;
  }

  function clearPositions(raw) {
    // Only recognized marker spans are syntax. A lone § is literal draft data.
    return String(raw ?? "").replace(POSITION, (_, original) => original ?? "");
  }

  function requestFieldSpans(raw) {
    // Locate raw spans only; the shared HTTP parser remains the validator.
    // Matching separately matters: two literal § in different fields are not
    // a position in the engine and must never be paired by an editor action.
    const boundary = /\r?\n\r?\n/.exec(raw);
    const headEnd = boundary ? boundary.index : raw.length;
    const head = raw.slice(0, headEnd);
    const spans = [];
    let first = true;
    for (const line of head.matchAll(/[^\r\n]+/g)) {
      const offset = line.index, text = line[0];
      if (first) {
        first = false;
        const request = REQUEST_LINE.exec(text);
        if (!request) continue;
        spans.push([offset, offset + request[1].trimEnd().length]);
        const start = offset + request[1].length;
        const target = request[2], absolute = /^https?:\/\//i.exec(target);
        if (absolute) {
          const authorityStart = start + absolute[0].length;
          const pathIndex = target.slice(absolute[0].length).search(/[/?]/);
          const authorityEnd = pathIndex < 0 ? start + target.length : authorityStart + pathIndex;
          spans.push([authorityStart, authorityEnd]);
          if (authorityEnd < start + target.length) spans.push([authorityEnd, start + target.length]);
        } else spans.push([start, start + target.length]);
      } else {
        const colon = text.indexOf(":");
        if (colon < 0) continue;
        spans.push([offset, offset + colon], [offset + colon + 1, offset + text.length]);
      }
    }
    if (boundary) spans.push([boundary.index + boundary[0].length, raw.length]);
    return spans;
  }

  function clearRequestPositions(raw) {
    raw = String(raw ?? "");
    let next = "", cursor = 0;
    for (const [start, end] of requestFieldSpans(raw)) {
      next += raw.slice(cursor, start) + clearPositions(raw.slice(start, end));
      cursor = end;
    }
    return next + raw.slice(cursor);
  }

  function removeRequestSelection(raw, start, end) {
    raw = String(raw ?? "");
    if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || end < start || end > raw.length) {
      throw new Error("Select a marked position in the current request draft.");
    }
    for (const offset of [start, end]) {
      if (offset > 0 && /[\uD800-\uDBFF]/.test(raw[offset - 1]) && /[\uDC00-\uDFFF]/.test(raw[offset] || "")) {
        throw new Error("Select a complete character.");
      }
      if (raw[offset - 1] === "\r" && raw[offset] === "\n") throw new Error("Select a value without splitting a line break.");
    }
    const selected = [], remaining = [];
    for (const [from, to] of requestFieldSpans(raw)) {
      for (const match of positions(raw.slice(from, to))) {
        const first = from + match.index, after = first + match[0].length;
        const inside = start > first && end < after;
        const contains = start <= first && end >= after;
        const overlaps = start < after && end > first;
        if (inside || contains) selected.push({ first, after, original: match[1] ?? "" });
        else if (overlaps) throw new Error("Select the whole marked position or place the caret inside it.");
        else remaining.push(match[0]);
      }
    }
    if (!selected.length) throw new Error("Select a marked position or place the caret inside it.");
    if (selected.some(item => positions(item.original).length)) {
      throw new Error("Removing these markers would expose another position; edit this value directly.");
    }
    let text = "", cursor = 0, removed = 0;
    for (const item of selected) {
      text += raw.slice(cursor, item.first) + item.original;
      removed += item.after - item.first - item.original.length;
      cursor = item.after;
    }
    text += raw.slice(cursor);
    const after = requestFieldSpans(text).flatMap(([from, to]) => positions(text.slice(from, to)).map(match => match[0]));
    if (after.length !== remaining.length || after.some((value, index) => value !== remaining[index])) {
      throw new Error("Removing these markers would expose another position; edit this value directly.");
    }
    return { text, from: selected[0].first, to: selected[selected.length - 1].after - removed };
  }

  function markRequestSelection(raw, start, end) {
    raw = String(raw ?? "");
    const field = requestFieldSpans(raw).find(([from, to]) => start >= from && end <= to);
    if (!field) throw new Error("Select a value within one request field, not across headers or the request line.");
    const [from, to] = field;
    return raw.slice(0, from) + replaceSelection(raw.slice(from, to), start - from, end - from) + raw.slice(to);
  }

  const isHeader = (header, name) => header.name.toLowerCase() === name;
  const markerCount = value => positions(value).length;

  // What a payload cannot carry raw in a request target, or what would end its
  // value early, is percent-encoded; `%`, `/` and `.` stay. Mirrors
  // encode_url_payload in src/fuzzer.rs.
  function encodeUrlPayload(payload) {
    let encoded = "";
    for (const byte of encoder.encode(String(payload))) {
      const char = String.fromCharCode(byte);
      encoded += /[A-Za-z0-9\-._~!$'()*,/:@%]/.test(char) ? char : `%${byte.toString(16).toUpperCase().padStart(2, "0")}`;
    }
    return encoded;
  }

  // A lone `%` too: a password in a list can have one. Mirrors
  // encode_form_payload in src/fuzzer.rs.
  const encodeFormPayload = payload => encodeUrlPayload(payload).replace(/%(?![0-9A-Fa-f]{2})/g, "%25");

  // What the body is: `curl -d` calls JSON a form. Mirrors has_form_body and
  // has_json_body in src/model.rs.
  function bodyKind(template) {
    const type = (template.headers.find(header => isHeader(header, "content-type"))?.value ?? "").toLowerCase();
    let body = template.body;
    try {
      if (template.body_encoding === "base64") body = binaryBodyOriginals(body);
    } catch (_) {
      return ""; // Not Base64, which preflight says.
    }
    if (/^\s*(?:\[|\{(?!\{))/.test(body)) return "json";
    if (type.split(";")[0].trim() === "application/x-www-form-urlencoded") return "form";
    return type.includes("json") ? "json" : "";
  }

  // Tells whether what follows the text read so far is in a JSON string, as
  // PlaceReader in src/sequence.rs does.
  function jsonStringReader() {
    let inString = false, escaped = false;
    return text => {
      for (const char of text) {
        if (escaped) escaped = false;
        else if (char === "\\") escaped = inString;
        else if (char === '"') inString = !inString;
      }
      return inString;
    };
  }

  // Sending order: Sniper takes each position in turn through every payload.
  function planRequests(attackType, positionCount, payloadCount) {
    if (attackType !== "sniper") return Array.from({ length: payloadCount }, (_, payload) => [null, payload]);
    return Array.from({ length: positionCount * payloadCount }, (_, index) => [Math.floor(index / payloadCount), index % payloadCount]);
  }

  function templateShape(template) {
    if (!template || ["scheme", "host", "method", "path", "body"].some(key => typeof template[key] !== "string")
      || !Array.isArray(template.headers) || template.headers.some(header => !header || typeof header.name !== "string" || typeof header.value !== "string")) {
      throw new Error("Preview needs a request validated by the request editor.");
    }
  }

  function base64Length(value) {
    // Rust STANDARD decoding requires canonical padding and zero unused bits;
    // atob and Buffer alone also accept encodings that the backend rejects.
    if (value.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(value)) return null;
    const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if (value.endsWith("==") && (alphabet.indexOf(value[value.length - 3]) & 15)) return null;
    if (value.endsWith("=") && !value.endsWith("==") && (alphabet.indexOf(value[value.length - 2]) & 3)) return null;
    return value.length / 4 * 3 - (value.endsWith("==") ? 2 : value.endsWith("=") ? 1 : 0);
  }

  // A body that is not text keeps its positions between Base64 pieces, each
  // piece and each original Base64 by itself, as src/fuzzer.rs reads it: `§`
  // and `$` are not Base64, so no byte pairs up into a position. The editor
  // shows the bytes, one character per byte, with byte A7 (`§`) as BYTE_A7 so
  // that it never pairs with a typed `§`, and the `$` of bytes that spell
  // `$payload` as BYTE_24 so that they never read as `$payload$`.
  const BYTE_A7 = "\uE0A7";
  const BYTE_24 = "\uE024";

  function base64Piece(piece) {
    if (base64Length(piece) === null) throw new Error("The request body is not valid Base64 around its positions.");
    return atob(piece);
  }

  /** A binary body in order: strings of bytes, one character per byte, and
   * `{ original, payload }` for each position, `payload` for `$payload$`. */
  function binaryBodyParts(body) {
    const parts = [];
    let cursor = 0;
    for (const found of positions(body)) {
      parts.push(base64Piece(body.slice(cursor, found.index)));
      parts.push({ original: found[1] === undefined ? "" : base64Piece(found[1]), payload: found[1] === undefined });
      cursor = found.index + found[0].length;
    }
    parts.push(base64Piece(body.slice(cursor)));
    return parts;
  }

  /** A binary body's bytes with every position at its original. */
  function binaryBodyOriginals(body) {
    return binaryBodyParts(String(body ?? "")).map(part => typeof part === "string" ? part : part.original).join("");
  }

  const latin1 = values => {
    let text = "";
    for (const value of values) text += String.fromCharCode(value);
    return text;
  };

  /** A stored binary body as the editor shows it, or null when it is not
   * Base64 around its positions. `read` gives the text of bytes that are one. */
  function showBinaryBody(body, read = bytes => bytes) {
    let parts;
    try {
      parts = binaryBodyParts(String(body ?? ""));
    } catch (_) {
      return null;
    }
    const shown = value => read(value).replaceAll("\xa7", BYTE_A7).replace(/\$(?=payload)/g, BYTE_24);
    return parts.map(part => typeof part === "string" ? shown(part)
      : part.payload ? MARKER : `§${shown(part.original)}§`).join("");
  }

  /** The editor's text of a binary body, stored again. A character up to U+00FF
   * is that byte, BYTE_A7 is byte A7 and BYTE_24 is `$`; any other character can only have been
   * typed, and goes as UTF-8. `write` is the inverse of `read`. */
  function storeBinaryBody(text, write = null) {
    text = String(text ?? "");
    const piece = value => {
      if (write) return btoa(write(value.replaceAll(BYTE_A7, "\xa7").replaceAll(BYTE_24, "$")));
      // Bytes alone, the usual case, go to btoa as they are: this runs on edits.
      if (!/[^\x00-\xff]/.test(value)) return btoa(value);
      let raw = "";
      for (const character of value) {
        if (character === BYTE_A7) raw += "\xa7";
        else if (character === BYTE_24) raw += "$";
        else raw += character.codePointAt(0) <= 0xff ? character : latin1(encoder.encode(character));
      }
      return btoa(raw);
    };
    let stored = "", cursor = 0;
    for (const found of positions(text)) {
      stored += piece(text.slice(cursor, found.index)) + (found[1] === undefined ? MARKER : `§${piece(found[1])}§`);
      cursor = found.index + found[0].length;
    }
    return stored + piece(text.slice(cursor));
  }

  // The payload goes into `position`, or into every position when it is null
  // (Battering ram); the others keep their originals. An array is Pitchfork's,
  // one payload for each position. Positions count in the
  // order build_request uses: method, path, the authority when no Host header
  // names it, headers, body.
  // `setsLength` is the setting that sets Content-Length again, and
  // `namesAServer` whether a request can go to a host.
  function expandTemplate(template, payload, { position = null, urlEncode = false, setsLength = true, namesAServer = () => true } = {}) {
    templateShape(template);
    if ([payload].flat().some(value => typeof value !== "string")) throw new Error("Payload must be a string.");
    const at = here => Array.isArray(payload) ? payload[here] : payload;
    const request = { ...template, headers: template.headers.map(header => ({ ...header })) };
    const hasHost = request.headers.some(header => isHeader(header, "host"));
    const kind = urlEncode ? bodyKind(template) : "", readJson = jsonStringReader();
    // `before` is what the body has before this position. Its original is read
    // also where a payload goes: the quote of one payload must not turn the
    // next position inside out.
    const inBody = (value, before, original) => {
      if (kind !== "json") return kind === "form" ? encodeFormPayload(value) : value;
      const inString = readJson(before);
      readJson(original);
      return inString ? JSON.stringify(value).slice(1, -1) : value;
    };
    let next = 0;
    const fill = (value, encode = payload => payload) => value.replace(POSITION, (_match, original) => {
      const here = next++;
      if (position === null || position === here) return encode(at(here));
      return original ?? "";
    });
    request.method = fill(request.method);
    request.path = fill(request.path, urlEncode ? encodeUrlPayload : undefined);
    if (!hasHost) request.host = fill(request.host);
    for (const header of request.headers) {
      header.name = fill(header.name);
      header.value = fill(header.value);
    }
    if (request.body_encoding === "base64" && positions(request.body).length) {
      // The payload goes into the bytes, and the whole body back to Base64.
      let filled = "", before = "";
      for (const part of binaryBodyParts(request.body)) {
        if (typeof part === "string") {
          filled += part;
          before = part;
          continue;
        }
        const here = next++, written = inBody(at(here), before, part.original);
        filled += position === null || position === here ? latin1(encoder.encode(written)) : part.original;
      }
      request.body = btoa(filled);
    } else {
      let read = 0;
      request.body = request.body.replace(POSITION, (found, original = "", from) => {
        const here = next++, written = inBody(at(here), template.body.slice(read, from), original);
        read = from + found.length;
        return position === null || position === here ? written : original;
      });
    }
    const host = request.headers.find(header => isHeader(header, "host"));
    if (host) request.host = namesAServer(host.value.trim()) ? host.value.trim() : clearPositions(template.host);
    // A length that is a position is the payload's.
    if (setsLength && !template.headers.some(header => isHeader(header, "content-length") && markerCount(header.value))) {
      const length = request.body_encoding === "base64" ? base64Length(request.body) : bytes(request.body);
      for (const header of request.headers) {
        if (length !== null && isHeader(header, "content-length")) header.value = String(length);
      }
    }
    return request;
  }

  function requestBudget(template, urlEncode = false) {
    const hasHost = template.headers.some(header => isHeader(header, "host"));
    // Parse once in renderer position order. Admission keeps legacy authority
    // accounting before Host/Content-Length normalization; only the renderer's
    // final field-byte check is authoritative. Encoded payloads retain the 3x bound.
    const fields = [[template.method, 1], [template.path, urlEncode ? 3 : 1]];
    if (!hasHost) fields.push([template.host, 1]);
    for (const header of template.headers) fields.push([header.name, 1], [header.value, 1]);
    // A form writes `%01` for one byte, and JSON `\\u0001`. Base64 sends 4 bytes
    // for every 3 a payload puts in the body.
    const encoded = urlEncode ? { form: 3, json: 6 }[bodyKind(template)] ?? 1 : 1;
    fields.push([template.body, template.body_encoding === "base64" ? Math.ceil(encoded * 4 / 3) : encoded]);
    let base = bytes(template.scheme) + (hasHost ? bytes(template.host) : 0), originals = 0;
    const markers = [];
    for (const [value, multiplier] of fields) {
      base += bytes(value);
      for (const found of positions(value)) {
        base -= bytes(found[0]);
        const original = bytes(found[1] ?? "");
        originals += original;
        markers.push({ original, multiplier });
      }
    }
    // `payloadBytes` is an array for Pitchfork, one size for each position.
    const size = (payloadBytes, position = null) => position === null
      ? markers.reduce((total, marker, here) => total + (payloadBytes[here] ?? payloadBytes) * marker.multiplier, base)
      : base + originals - markers[position].original + payloadBytes * markers[position].multiplier;
    const maxSize = (payloadBytes, attackType) => attackType === "sniper" && markers.length
      ? markers.reduce((largest, _marker, position) => Math.max(largest, size(payloadBytes, position)), 0)
      : size(payloadBytes);
    return { markers: markers.length, size, maxSize };
  }

  function authorityParts(value) {
    const bracketed = /^(\[[^\]]+\])(?::(\d+))?$/.exec(value);
    const plain = /^([^:]+)(?::(\d+))?$/.exec(value);
    const match = bracketed || plain;
    return match ? { host: match[1], port: match[2] || "" } : { host: value.includes(":") ? `[${value}]` : value, port: "" };
  }

  function effectiveTarget(template, target) {
    const request = authorityParts(template.host.trim());
    const scheme = String(target?.scheme || template.scheme).trim();
    const destination = target?.host ? authorityParts(String(target.host).trim()) : request;
    const port = String(target?.port || destination.port || request.port || (scheme.toLowerCase() === "http" ? "80" : "443"));
    return `${scheme}://${destination.host}:${port}`;
  }

  /** `payloads` is a list, or for Pitchfork a list of lists: one for each
   * position from the first on, those that lack are empty. */
  function preflight(template, payloads, { target = null, httpVersion = null, attackType = "battering_ram", urlEncode = false, setsLength = true, namesAServer = undefined, replaceRules = false } = {}) {
    templateShape(template);
    const budget = requestBudget(template, urlEncode);
    const lists = attackType === "pitchfork" ? Array.from({ length: budget.markers }, (_, at) => payloads[at] || []) : null;
    const validation = validatePayloads(lists ? lists.flat() : payloads);
    const errors = validation.errors.slice();
    // Request N takes payload N of each list, until the shortest ends.
    const lengths = (lists || []).map(list => list.length);
    const rows = lists ? Array.from({ length: Math.min(...lengths, validation.count) }, (_, row) => lists.map(list => list[row])) : validation.payloads;
    if (validation.count && lengths.includes(0)) errors.push(`Position ${lengths.indexOf(0) + 1} has no payloads.`);
    const shortest = new Set(lengths).size > 1 ? lengths.indexOf(Math.min(...lengths)) : null;
    const warnings = replaceRules ? ["Replace rules apply to these requests."] : [];
    if (!budget.markers) errors.push("Mark at least one position: choose a value and mark it, or write §value§ or $payload$ in the request.");
    if (budget.markers > limits.markers) errors.push(`Fuzzer request templates cannot contain more than ${limits.markers} positions`);
    const plan = planRequests(attackType, budget.markers, rows.length);
    if (plan.length > limits.requests) {
      errors.push(`This attack would send ${plan.length} requests; an attack sends at most ${limits.requests}. Use fewer payloads or positions.`);
    }
    if (template.preview_truncated) errors.push("The request body preview is truncated. Load or supply the complete body first.");
    if (template.body_encoding === "base64" && positions(template.body).length) {
      try {
        binaryBodyParts(template.body);
      } catch (error) {
        errors.push(error.message);
      }
    }
    const maxExpandedRequestBytes = lists ? rows.reduce((largest, row) => Math.max(largest, budget.size(row.map(bytes))), 0)
      : budget.maxSize(validation.maxPayloadBytes, attackType);
    if (validation.count && maxExpandedRequestBytes > limits.expandedRequestBytes) {
      errors.push(`An expanded request exceeds the ${limits.expandedRequestBytes} byte limit.`);
    }
    const hostHeader = template.headers.find(header => isHeader(header, "host"));
    if (markerCount(hostHeader ? hostHeader.value : template.host)) {
      warnings.push("Host markers can send payloads to other hosts. Check where each request goes.");
    }
    if (template.headers.some(header => markerCount(header.name))) {
      warnings.push("Header-name markers can change the host or length headers. Check each request.");
    }
    const samples = [];
    let sampleBytes = 0, samplesOmitted = 0;
    if (!errors.length) {
      for (let index = 0; index < Math.min(limits.samples, plan.length); index += 1) {
        const [position, payloadIndex] = plan[index];
        const payload = rows[payloadIndex];
        const estimatedBytes = budget.size(lists ? payload.map(bytes) : bytes(payload), position);
        // Host occurs both in the request model and headers after expansion.
        // Leave room for that copy and a normalized Content-Length record.
        const previewBytes = 2 * estimatedBytes + bytes([payload].flat().join("")) + 256 + 32 * template.headers.length;
        if (sampleBytes + previewBytes > limits.sampleBytes) { samplesOmitted += 1; continue; }
        const request = expandTemplate(template, payload, { position, urlEncode, setsLength, namesAServer });
        samples.push({ index, payload, position, request, estimatedBytes, effectiveTarget: effectiveTarget(request, target) });
        sampleBytes += previewBytes;
      }
    }
    if (samplesOmitted) warnings.push(`${samplesOmitted} request${samplesOmitted === 1 ? " is" : "s are"} too large to preview.`);
    return {
      valid: !errors.length, errors, warnings,
      markerCount: budget.markers, payloadCount: validation.count, requestCount: plan.length, attackType, payloadLists: lists, shortest,
      totalPayloadBytes: validation.totalBytes, maxPayloadBytes: validation.maxPayloadBytes,
      maxExpandedRequestBytes, effectiveTarget: effectiveTarget(template, target),
      httpVersion: httpVersion || template.http_version || null, limits, samples, samplesOmitted,
    };
  }

  // ── The value a column of the results shows ──

  const NOT_FOUND = "This value cannot be found in other responses.";
  const literally = value => value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replace(/\s+/g, "\\s+");

  // What stands before a selected value, as a pattern: the name before a `:` or
  // a `=`, the tag, or the last word or sign on its line. `open` is the quote
  // the value stands in.
  function valueLead(text, from) {
    const before = text.slice(0, from), line = before.slice(before.lastIndexOf("\n") + 1).slice(-400);
    const named = /([^\s"'<>&?;,=:{}()[\]]+)(["']?)\s*([:=])\s*(["']?)$/.exec(line);
    if (named) {
      const [found, name, quote, sign, open] = named;
      return { name, open, at: from - found.length, pattern: `${/^\w/.test(name) ? "\\b" : ""}${literally(name)}${quote}\\s*${sign}\\s*` };
    }
    const found = (/<[^<>]*>\s*$/.exec(line) || /[\w-]+\s*$/.exec(line) || /[^\w\s]\s*$/.exec(line))?.[0]
      // The first on its line. A pane lays JSON out anew, so there the sign counts.
      || /(?:[[,]|\n)\s*$/.exec(before)?.[0];
    if (!found) return { open: "", at: 0, pattern: "^\\s*" };
    const lead = found[0] === "\n" ? "\\n" : literally(found.trimEnd()), isWord = /^\w/.test(found);
    return { open: "", at: from - found.length, pattern: isWord ? `\\b${lead}${/\s$/.test(found) ? "\\s+" : ""}` : `${lead}\\s*` };
  }

  // Takes the text at `from`…`to` out of any response like this one: what
  // stands before it, counted from the start, and then the value to its end.
  // Where another kind of value stands at that place it takes none, and does
  // not go on to a later one: that is somebody else's.
  function valuePattern(text, from, to) {
    const value = text.slice(from, to), next = text[to] ?? "\n", lead = valueLead(text, from);
    let earlier = 0, at = -1;
    for (const found of text.matchAll(new RegExp(lead.pattern, "g"))) {
      at = found.index;
      if (at >= lead.at) break;
      earlier += 1;
    }
    if (at !== lead.at) throw new Error(NOT_FOUND);
    // The server looks for each of them again in every response.
    if (earlier > 100) throw new Error("Too many like it stand before this value. Select one nearer to the start.");
    const ends = "\\s\"'<>,;&}\\])", isWord = !new RegExp(`[${ends}]`).test(value);
    // `ann` of `ann@example.com` ends at the @.
    const until = new RegExp(`[${ends}\\w]`).test(next) && (isWord || next === "\n") ? "" : next.replace(/[[\]\\^-]/, "\\$&");
    const taken = next === '"' ? '(?:[^"\\\\]|\\\\.)*' : next === "'" || next === "<" ? `[^${next}]*`
      : `[^${isWord ? ends : "\\r\\n"}${until}]+`;
    const skipped = earlier ? `(?:${lead.pattern}[\\s\\S]*?){${earlier}}` : "";
    const pattern = `${skipped}${lead.pattern}(?:${lead.open}(${taken})|)`;
    // In a text with too few of them the pattern would try each way to find more.
    const takes = other => (other.match(new RegExp(lead.pattern, "g"))?.length > earlier ? new RegExp(pattern).exec(other)?.[1] : undefined);
    return { name: lead.name, pattern, takes };
  }

  // Where in `raw` the character stands that has `count` others before it, not
  // counting spaces.
  function placeAfter(raw, count) {
    let at = 0;
    for (; at < raw.length; at += 1) if (/\S/.test(raw[at]) && !count--) break;
    return at;
  }

  /** The rule that takes the selected value out of a response, as a step of a
   * Sequence has one. `text` is the response as its pane shows it, and `raw` as
   * it came: Pretty changes only the space between its parts. */
  function valueRule(text, from, to, raw = text) {
    if (from < 0) from = to = 0;
    while (from < to && /\s/.test(text[from])) from += 1;
    while (from < to && /\s/.test(text[to - 1])) to -= 1;
    // With its quotes or without them it is the same value.
    if (to - from > 2 && text[from] === '"' && text[to - 1] === '"') { from += 1; to -= 1; }
    if (from === to || text.slice(from, to).includes("\n")) throw new Error("Select one value on one line.");
    const selected = text.slice(from, to), before = at => text.slice(0, at).replace(/\s+/g, "").length;
    [text, from, to] = [raw, placeAfter(raw, before(from)), placeAfter(raw, before(to) - 1) + 1];
    const blank = text.indexOf("\n\n"), headEnd = blank < 0 ? text.length : blank;
    if (from >= headEnd) {
      const body = headEnd + 2;
      const { name, pattern, takes } = valuePattern(text.slice(body), from - body, to - body);
      if (!takes(text.slice(body))?.startsWith(selected)) throw new Error(NOT_FOUND);
      return { variable_name: name || "Value", source: "response_body", pattern, group: 1 };
    }
    const start = text.lastIndexOf("\n", from - 1) + 1, line = text.slice(start).split("\n", 1)[0];
    const [head, header] = /^([^:\s]+):\s*/.exec(line) || [];
    if (!start || !head || from < start + head.length) throw new Error("Select a value in a header or in the body.");
    const rule = { variable_name: header, source: "response_header", pattern: header, group: 1 };
    const isWhole = from === start + head.length && to === start + line.length;
    const { name, pattern, takes } = isWhole ? { takes: value => value } : valuePattern(line.slice(head.length), from - start - head.length, to - start - head.length);
    const own = takes(line.slice(head.length));
    if (!own?.startsWith(selected)) throw new Error(NOT_FOUND);
    // The server takes the first header of this name that the rule fits.
    for (const other of text.slice(0, headEnd).split("\n").slice(1)) {
      const [its, itsName] = /^([^:\s]+):\s*/.exec(other) || [];
      if (itsName?.toLowerCase() !== header.toLowerCase()) continue;
      const taken = takes(other.slice(its.length));
      if (taken === own) break;
      if (taken !== undefined) throw new Error(`The column would show an earlier ${header}.`);
    }
    return isWhole ? rule : { ...rule, variable_name: name || header, pattern: `${header}: ${pattern}` };
  }

  const api = Object.freeze({ MARKER, BYTE_A7, BYTE_24, limits, presets, NEXT_LIST, payloadLines, payloadText, payloadLists, withPayloadList, validatePayloads, numericRange, candidates, replaceSelection, clearPositions, clearRequestPositions, removeRequestSelection, markRequestSelection, encodeUrlPayload, planRequests, showBinaryBody, storeBinaryBody, binaryBodyOriginals, expandTemplate, preflight, valueRule });
  if (typeof module === "object" && module.exports) module.exports = api;
  if (root) root.SniperFuzzerWorkflow = api;
})(typeof window !== "undefined" ? window : null);
