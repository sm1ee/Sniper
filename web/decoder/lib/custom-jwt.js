const INDEX = {
  HEADER: 0,
  PAYLOAD: 1,
  SIGNATURE: 2
};

function base64UrlToBase64(value) {
  const normalized = String(value || "").replace(/\s+/g, "").replace(/-/g, "+").replace(/_/g, "/");
  return normalized + "=".repeat((4 - normalized.length % 4) % 4);
}

function base64ToBase64Url(value) {
  return value.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
}

function encodeUtf8Base64Url(value) {
  const bytes = new TextEncoder().encode(value);
  let binary = "";

  for (let i = 0; i < bytes.length; i++) {
    binary += String.fromCharCode(bytes[i]);
  }

  return base64ToBase64Url(btoa(binary));
}

function decodeUtf8Base64Url(value) {
  const binary = atob(base64UrlToBase64(value));
  const bytes = new Uint8Array(binary.length);

  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }

  return new TextDecoder().decode(bytes);
}

function splitToken(token) {
  const parts = String(token || "").trim().split(".");

  return {
    header: parts[INDEX.HEADER] || "",
    payload: parts[INDEX.PAYLOAD] || "",
    signature: parts.slice(INDEX.SIGNATURE).join(".")
  };
}

function parseJsonSegment(segment) {
  return JSON.parse(decodeUtf8Base64Url(segment));
}

function extractJsonObject(input, startIndex) {
  let depth = 0;
  let inString = false;
  let escaped = false;
  let start = -1;

  for (let i = startIndex; i < input.length; i++) {
    const char = input[i];

    if (start === -1) {
      if (char === "{") {
        start = i;
        depth = 1;
      }
      continue;
    }

    if (escaped) {
      escaped = false;
      continue;
    }

    if (char === "\\") {
      escaped = true;
      continue;
    }

    if (char === "\"") {
      inString = !inString;
      continue;
    }

    if (inString) {
      continue;
    }

    if (char === "{") {
      depth += 1;
      continue;
    }

    if (char === "}") {
      depth -= 1;
      if (depth === 0) {
        return {
          value: input.slice(start, i + 1),
          endIndex: i + 1
        };
      }
    }
  }

  return null;
}

function extractJwtParts(input) {
  const header = extractJsonObject(input, 0);
  if (!header) {
    throw new Error("Invalid JWT header");
  }

  const payload = extractJsonObject(input, header.endIndex);
  if (!payload) {
    throw new Error("Invalid JWT payload");
  }

  const signature = input.slice(payload.endIndex).replace(/^\s*\.\s*/, "").trim();

  return {
    header: compactJsonText(header.value),
    payload: compactJsonText(payload.value),
    signature: signature
  };
}

function compactJsonText(jsonString) {
  // As formatJsonText does, keep every token: a token rebuilt from the parsed
  // value would carry a rounded id, or lack a repeated key.
  JSON.parse(jsonString);
  return jsonString.replace(/"(?:\\[\s\S]|[^"\\])*"|\s+/g, (part) => part[0] === '"' ? part : "");
}

function encodeJsonObject(object) {
  return encodeUtf8Base64Url(JSON.stringify(object));
}

function rewriteHeader(token, mutateHeader, includeSignature) {
  const parts = splitToken(token);
  if (!parts.header || !parts.payload) {
    throw new Error("Invalid token");
  }

  const header = parseJsonSegment(parts.header);
  mutateHeader(header);

  return encodeJsonObject(header) + "." + parts.payload + "." + (includeSignature ? parts.signature : "");
}

const customjwt = {
  decode: (token) => {
    try {
      if (!token) {
        throw new Error("Empty token");
      }

      const parts = splitToken(token);
      if (!parts.header || !parts.payload) {
        throw new Error("Invalid token");
      }

      const show = (segment) => formatJsonText(decodeUtf8Base64Url(segment), '"', "    ");

      return show(parts.header) + "." + show(parts.payload) + "." + parts.signature;
    } catch (error) {
      return "";
    }
  },

  encode: (token) => {
    try {
      if (!token) {
        throw new Error("Empty token");
      }

      const parts = extractJwtParts(token);

      return encodeUtf8Base64Url(parts.header) + "." + encodeUtf8Base64Url(parts.payload) + "." + parts.signature;
    } catch (error) {
      return "";
    }
  },

  // Takes the token, or its decoded text as it was edited.
  sign: (token, key) => {
    if (!key) return "";
    try {
      const parts = splitToken(token.includes("{") ? customjwt.encode(token) : token);
      const bits = /^HS(256|384|512)$/.exec(parseJsonSegment(parts.header).alg)[1];
      parseJsonSegment(parts.payload);
      const signed = parts.header + "." + parts.payload;
      return signed + "." + base64ToBase64Url(CryptoJS["HmacSHA" + bits](signed, key).toString(CryptoJS.enc.Base64));
    } catch (error) {
      return "";
    }
  },

  // For a server that keeps its key in Base64, as Spring's often do.
  signBase64: (token, key) => /^(?=.)(?:[\w+/-]{4})*(?:[\w+/-]{2}==|[\w+/-]{3}=)?$/.test(key)
    ? customjwt.sign(token, CryptoJS.enc.Base64.parse(base64UrlToBase64(key))) : "",

  none: (token) => {
    try {
      return rewriteHeader(token, function (header) {
        header.alg = "none";
      }, false);
    } catch (error) {
      return "";
    }
  },

  NonE: (token) => {
    try {
      return rewriteHeader(token, function (header) {
        header.alg = "NonE";
      }, false);
    } catch (error) {
      return "";
    }
  },

  NONE: (token) => {
    try {
      return rewriteHeader(token, function (header) {
        header.alg = "NONE";
      }, false);
    } catch (error) {
      return "";
    }
  },

  JKU: (token, url) => {
    try {
      return rewriteHeader(token, function (header) {
        if (!url || !header.alg || header.alg.indexOf("RS") === -1) {
          throw new Error("Unsupported token");
        }
        header.jku = url;
      }, false);
    } catch (error) {
      return "";
    }
  },

  X5U: (token, url) => {
    try {
      return rewriteHeader(token, function (header) {
        if (!url || !header.alg || header.alg.indexOf("RS") === -1) {
          throw new Error("Unsupported token");
        }
        header.x5u = url;
      }, false);
    } catch (error) {
      return "";
    }
  },

  KID: (token, url) => {
    try {
      return rewriteHeader(token, function (header) {
        if (!url) {
          throw new Error("Missing kid");
        }
        header.kid = url;
      }, true);
    } catch (error) {
      return "";
    }
  }
};
