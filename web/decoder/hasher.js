var tabs = {
  hash : 1,
  hmac : 2,
  crc : 3,
  cipher : 4,
  net : 5,
  time : 6,
  encode : 7,
  number : 8,
  morse: 9,
  jwt: 10,
  json: 11,
  password: 12,
  string: 13
};

/*
 *  Copy to clipboard
 */
function copyToClipboard(id) {
  var textarea = $("#"+id);
  var value = textarea.val();

  if (typeof window !== "undefined" && typeof window.copyTextToClipboard === "function") {
    return window.copyTextToClipboard(value);
  }

  return new Promise(function (resolve, reject) {
    try {
      if (navigator.clipboard && window.isSecureContext) {
        resolve(navigator.clipboard.writeText(value));
        return;
      }

      textarea.select();
      if (!document.execCommand("copy")) {
        throw new Error("Clipboard copy failed");
      }
      resolve();
    } catch (err) {
      reject(err);
    }
  });
}

function stringifyValue(value) {
  if (value == null) {
    return "";
  }

  return String(value);
}

// Typed results are opt-in: legacy transforms still return their original strings.
function decoderCalculateResult(element, input, password) {
  try {
    if (typeof element.calculateResult === "function") {
      var result = element.calculateResult(input, password);
      return { value: stringifyValue(result.value), success: result.success };
    }
    return { value: stringifyValue(element.calculate(input, password)) };
  } catch (err) {
    return { value: "Error: " + (err && err.message ? err.message : "Calculation failed"), success: false };
  }
}

function safeUriTransform(transform, input) {
  return safeUriTransformResult(transform, input).value;
}

function safeUriTransformResult(transform, input) {
  try {
    return { value: transform(input), success: true };
  } catch (err) {
    return { value: "Parse error", success: false };
  }
}

function parseDecoderBase64(input) {
  // CryptoJS accepts invalid characters and ignores everything after '='.
  // Validate only these Tools inputs; other CryptoJS consumers keep their behavior.
  // Tokens and cookies write + and / as - and _ (base64url).
  var normalized = input.replace(/\s/g, "").replace(/-/g, "+").replace(/_/g, "/");
  var parts = /^([A-Za-z0-9+/]*)(={0,2})$/.exec(normalized);
  if (!parts || parts[0] !== normalized || parts[1].length % 4 === 1 ||
      (parts[2].length > 0 && normalized.length % 4 !== 0)) {
    return null;
  }
  return CryptoJS.enc.Base64.parse(normalized);
}

function utf8StringToBytes(value) {
  return new TextEncoder().encode(value);
}

function bytesToUtf8String(bytes) {
  // U+FEFF belongs to the input here; dropping it breaks encode/decode round trips.
  return new TextDecoder("utf-8", { ignoreBOM: true }).decode(bytes);
}

function utf8StringToByteString(value) {
  // These legacy hash libraries consume one byte per character, unlike CryptoJS.
  // Use the same strict UTF-8 conversion as the other text hash tools.
  return CryptoJS.enc.Latin1.stringify(CryptoJS.enc.Utf8.parse(value));
}

function parseDecoderTime(input) {
  // What JavaScript and most APIs write. As seconds it would be after the year 5000.
  if (/^\d{12,13}$/.test(input)) return new Date(Number(input));
  // Unix output may be negative or fractional; leave all other date syntax alone.
  var unix = /^([+-]?)(\d+)(?:\.(\d+))?$/.exec(input);
  if (!unix || unix[0] !== input) {
    return new Date(input);
  }

  var seconds = Number(unix[2]);
  var fraction = unix[3] || "";
  // Check Date's range before truncating sub-millisecond digits toward zero.
  if (seconds > 8640000000000 || (seconds === 8640000000000 && /[1-9]/.test(fraction))) {
    return new Date(NaN);
  }
  // Both terms and their sum are exact integers within Date's safe-integer range.
  // Multiplying decimal seconds directly can turn 1.001 into 1000.9999999999999.
  var milliseconds = seconds * 1000 + Number((fraction + "000").slice(0, 3));
  return new Date(unix[1] === "-" ? -milliseconds : milliseconds);
}

function buildDecoderElements() {
  var elements = {};
  var add = function (key, tab, suffix, title, calculate, extra) {
    var entry = { id: tab + suffix, tab: tab, title: title, calculate: calculate };
    if (extra) {
      for (var prop in extra) entry[prop] = extra[prop];
    }
    elements[key] = entry;
  };
  var addResult = function (key, tab, suffix, title, calculateResult, extra) {
    var opts = { calculateResult: calculateResult };
    if (extra) {
      for (var prop in extra) opts[prop] = extra[prop];
    }
    add(key, tab, suffix, title, function (input, password) {
      return elements[key].calculateResult(input, password).value;
    }, opts);
  };
  var cipherDecrypt = function (cipher) {
    return function (input, password) {
      try {
        return { value: CryptoJS.enc.Utf8.stringify(cipher.decrypt(input, password)), success: true };
      } catch (err) {
        return { value: "", success: false };
      }
    };
  };
  var netCalc = function (fn) {
    return function (input) {
      var ipcalc = hasher.ipcalc;
      ipcalc.parse(input);
      return fn(ipcalc);
    };
  };
  var timeCalc = function (fn) {
    return function (input) {
      var date = parseDecoderTime(input);
      return !isNaN(date.getTime()) ? fn(date) : "";
    };
  };
  var pad2 = function (n) { return n < 10 ? "0" + n : n; };
  var formatSqlDate = function (d, utc) {
    var y = utc ? d.getUTCFullYear() : d.getFullYear();
    var m = pad2((utc ? d.getUTCMonth() : d.getMonth()) + 1);
    var day = pad2(utc ? d.getUTCDate() : d.getDate());
    var h = pad2(utc ? d.getUTCHours() : d.getHours());
    var i = pad2(utc ? d.getUTCMinutes() : d.getMinutes());
    var s = pad2(utc ? d.getUTCSeconds() : d.getSeconds());
    return y + "-" + m + "-" + day + " " + h + ":" + i + ":" + s;
  };
  var hexEncode = function (enc) {
    return function (input) {
      try {
        return CryptoJS.enc.Hex.stringify(enc.parse(input));
      } catch (err) {
        return "Parse error";
      }
    };
  };
  var hexDecode = function (enc, mod) {
    return function (input) {
      if (input.length % mod !== 0 || /[^0-9a-f]/i.test(input)) return { value: "NaN", success: false };
      try {
        return { value: enc.stringify(CryptoJS.enc.Hex.parse(input)), success: true };
      } catch (err) {
        return { value: "Parse error", success: false };
      }
    };
  };
  var base64DecodeResult = function (enc, errValue) {
    return function (input) {
      try {
        var words = parseDecoderBase64(input);
        if (words === null) return { value: "Invalid Base64 input", success: false };
        return { value: enc.stringify(words), success: true };
      } catch (err) {
        return { value: errValue, success: false };
      }
    };
  };
  var okResult = function (key) {
    return { calculateResult: function (input) { return { value: elements[key].calculate(input), success: true }; } };
  };

  // Hash
  [
    ["h1", "md5", "MD5", function (s) { return CryptoJS.MD5(s); }],
    ["h2", "sha1", "SHA-1", function (s) { return CryptoJS.SHA1(s); }],
    ["h3", "sha224", "SHA-224", function (s) { return CryptoJS.SHA224(s); }],
    ["h4", "sha256", "SHA-256", function (s) { return CryptoJS.SHA256(s); }],
    ["h5", "sha384", "SHA-384", function (s) { return CryptoJS.SHA384(s); }],
    ["h6", "sha512", "SHA-512", function (s) { return CryptoJS.SHA512(s); }],
    ["h8", "ripemd160", "RIPEMD-160", function (s) { return hex_rmd160(s); }],
    ["h7", "md4", "MD4", function (s) { return hex_md4(utf8StringToByteString(s)); }],
    ["h9", "whirpool", "Whirlpool", function (s) { return Whirlpool(utf8StringToByteString(s)); }],
  ].forEach(function (r) { add(r[0], tabs.hash, r[1], r[2], r[3]); });

  // HMAC
  [
    ["hm1", "md5", "HMAC-MD5", function (s, p) { return CryptoJS.HmacMD5(s, p); }],
    ["hm2", "sha1", "HMAC-SHA1", function (s, p) { return CryptoJS.HmacSHA1(s, p); }],
    ["hm3", "sha224", "HMAC-SHA224", function (s, p) { return CryptoJS.HmacSHA224(s, p); }],
    ["hm4", "sha256", "HMAC-SHA256", function (s, p) { return CryptoJS.HmacSHA256(s, p); }],
    ["hm5", "sha384", "HMAC-SHA384", function (s, p) { return CryptoJS.HmacSHA384(s, p); }],
    ["hm6", "sha512", "HMAC-SHA512", function (s, p) { return CryptoJS.HmacSHA512(s, p); }],
    ["hm7", "ripemd160", "HMAC-RIPEMD160", function (s, p) { return hex_hmac_rmd160(p, s); }],
    ["hm8", "md4", "HMAC-MD4", function (s, p) { return hex_hmac_md4(utf8StringToByteString(p), utf8StringToByteString(s)); }],
  ].forEach(function (r) { add(r[0], tabs.hmac, r[1], r[2], r[3]); });

  // CRC
  [
    ["c1", "crc8", "CRC-8 (polynomial 0x8D, reflected)", function (s) { return Hex8(Crc8Str(utf8StringToByteString(s))); }],
    ["c2", "crc16", "CRC-16 (XMODEM)", function (s) { return Hex16(Crc16Str(utf8StringToByteString(s))); }],
    ["c3", "fsc16", "FCS-16", function (s) { return Hex16(Fcs16Str(utf8StringToByteString(s))); }],
    ["c4", "crc32b", "FCS/CRC-32", function (s) { return Hex32(Crc32Str(utf8StringToByteString(s))); }],
  ].forEach(function (r) { add(r[0], tabs.crc, r[1], r[2], r[3]); });

  // Cipher (encrypt + decrypt)
  var ciphers = [
    ["ci1", "ci7", "aes256", "AES-256", function () { return CryptoJS.AES; }],
    ["ci2", "ci8", "des", "DES", function () { return CryptoJS.DES; }],
    ["ci3", "ci9", "tripledes", "TripleDES", function () { return CryptoJS.TripleDES; }],
    ["ci4", "ci10", "rabbit", "Rabbit", function () { return CryptoJS.Rabbit; }],
    ["ci5", "ci11", "rc4", "RC4", function () { return CryptoJS.RC4; }],
    ["ci6", "ci12", "rc4drop", "RC4Drop", function () { return CryptoJS.RC4Drop; }],
  ];
  ciphers.forEach(function (c) {
    add(c[0], tabs.cipher, c[2], c[3], function (s, p) { return c[4]().encrypt(s, p); });
  });
  ciphers.forEach(function (c) {
    addResult(c[1], tabs.cipher, c[2] + "-d", c[3] + " decrypt", function (s, p) { return cipherDecrypt(c[4]())(s, p); });
  });

  // Net
  add("net1", tabs.net, "ip2dec", "IP to Dec", netCalc(function (c) { return c.getIp() != null ? c.getIp() : ""; }));
  add("net2", tabs.net, "dec2ip", "Dec to IP", netCalc(function (c) { return c.getIp() != null ? c.intToOctetString(c.getIp()) : !c.isIpValid() ? "Invalid IP" : ""; }));
  add("net3", tabs.net, "ip2bin", "IP to Bin", netCalc(function (c) { return c.getIp() != null ? c.getPaddedBinString(c.getIp()) : ""; }), { ruler: 1 });
  add("net4", tabs.net, "ip2hex", "IP to Hex", netCalc(function (c) { return c.getIp() != null ? c.getIp().toString(16) : ""; }));
  add("net5", tabs.net, "network", "Network / netmask", netCalc(function (c) { return c.getNetmask() != null ? c.intToOctetString(c.getNetwork()) + "/" + c.intToOctetString(c.getNetmask()) : !c.isNetmaskValid() ? "Invalid netmask" : ""; }));
  add("net6", tabs.net, "hostmin", "Min host", netCalc(function (c) { return c.getNetmask() != null ? c.intToOctetString(c.gethHostMin()) : ""; }));
  add("net7", tabs.net, "hostmax", "Max host", netCalc(function (c) { return c.getNetmask() != null ? c.intToOctetString(c.gethHostMax()) : ""; }));
  add("net8", tabs.net, "broadcast", "Broadcast", netCalc(function (c) { return c.getNetmask() != null ? c.intToOctetString(c.getBroadcast()) : ""; }));
  add("net9", tabs.net, "hostnum", "Hosts", netCalc(function (c) { return c.getNetmask() != null ? c.gethHostCount() : ""; }));

  // Time
  add("time1", tabs.time, "date2ts", "Unixtime", timeCalc(function (d) { return d.getTime() / 1000; }));
  add("time2", tabs.time, "ts2date", "Local time", timeCalc(function (d) { return d.toLocaleString(); }));
  add("time3", tabs.time, "date2sql", "DATETIME (local)", timeCalc(function (d) { return formatSqlDate(d, false); }));
  add("time31", tabs.time, "date2sqlutc", "DATETIME (UTC)", timeCalc(function (d) { return formatSqlDate(d, true); }));
  add("time4", tabs.time, "ts2RFC1123", "RFC-1123", timeCalc(function (d) { return d.toUTCString(); }));
  add("time5", tabs.time, "date2iso", "ISO 8601", timeCalc(function (d) { return d.toISOString(); }));

  // Numbers
  add("n5", tabs.number, "i5", "Dec to Hex", function (s) { return numbers.decToHex(s); }, { ruler: 1 });
  add("n6", tabs.number, "i6", "Hex to Dec", function (s) { return numbers.hexToDec(s); });
  add("n7", tabs.number, "i7", "Dec to Bin", function (s) { return numbers.decToBin(s); }, { ruler: 1 });
  add("n8", tabs.number, "i8", "Bin to Dec", function (s) { return numbers.binToDec(s); });
  add("n9", tabs.number, "i3", "Dec to Roman", function (s) { return new RomanConverter().decToRoman(s); });
  add("n10", tabs.number, "i4", "Roman to Dec", function (s) { return new RomanConverter().romanToDec(s); });

  // Strings
  add("s1", tabs.string, "i1", "ASCII to Hex", function (s) {
    return /[^\x00-\xff]/.test(s) ? "Invalid ASCII input" : hexEncode(CryptoJS.enc.Latin1)(s);
  }, { ruler: 2 });
  addResult("s2", tabs.string, "i2", "Hex to ASCII", function (s) { return hexDecode(CryptoJS.enc.Latin1, 2)(s); });
  add("s3", tabs.string, "utf8-hex", "UTF-8 to Hex", function (s) { return hexEncode(CryptoJS.enc.Utf8)(s); }, { ruler: 2 });
  addResult("s4", tabs.string, "hex-utf8", "Hex to UTF-8", function (s) { return hexDecode(CryptoJS.enc.Utf8, 2)(s); });
  add("s5", tabs.string, "utf16-hex", "UTF-16 to Hex", function (s) { return hexEncode(CryptoJS.enc.Utf16)(s); }, { ruler: 2 });
  addResult("s6", tabs.string, "hex-utf16", "Hex to UTF-16", function (s) { return hexDecode(CryptoJS.enc.Utf16, 4)(s); });

  // Encode
  add("e1", tabs.encode, "base64", "Base64", function (s) {
    try { return CryptoJS.enc.Base64.stringify(CryptoJS.enc.Utf8.parse(s)); } catch (err) { return "Parse error"; }
  });
  addResult("e2", tabs.encode, "base64-d", "Base64 decode", function (s) { return base64DecodeResult(CryptoJS.enc.Utf8, "")(s); });
  addResult("e3", tabs.encode, "base64-d-h", "Base64 decode to Hex", function (s) { return base64DecodeResult(CryptoJS.enc.Hex, "Parse error")(s); }, { ruler: 2 });
  add("e4", tabs.encode, "encodeURI", "encodeURI()", function (s) { return encodeURI(s); }, okResult("e4"));
  add("e5", tabs.encode, "encodeURIComponent", "encodeURIComponent()", function (s) { return encodeURIComponent(s); }, okResult("e5"));
  addResult("e5u", tabs.encode, "urlencode-all", "URL encode (all characters)", function (s) {
    // Every UTF-8 byte, letters too, as Burp's Decoder encodes a URL:
    // encodeURIComponent() leaves letters and digits as they are.
    var bytes = new TextEncoder().encode(s), out = "";
    for (var i = 0; i < bytes.length; i++) out += "%" + (bytes[i] < 16 ? "0" : "") + bytes[i].toString(16).toUpperCase();
    return { value: out, success: true };
  });
  add("e6", tabs.encode, "decodeURI", "decodeURI()", function (s) { return safeUriTransform(decodeURI, s); }, { calculateResult: function (s) { return safeUriTransformResult(decodeURI, s); } });
  add("e7", tabs.encode, "decodeURIComponent", "decodeURIComponent()", function (s) { return safeUriTransform(decodeURIComponent, s); }, { calculateResult: function (s) { return safeUriTransformResult(decodeURIComponent, s); } });
  add("e8", tabs.encode, "htmlspecialchars", "HTML special chars", function (s) {
    return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#039;");
  }, okResult("e8"));
  add("e9", tabs.encode, "htmlspecialchars-d", "HTML special chars decode", function (s) {
    var entities = { "&amp;": "&", "&lt;": "<", "&gt;": ">", "&quot;": '"' };
    // A decoded ampersand must not start a second decode in the same pass.
    return s.replace(/&(?:amp|lt|gt|quot|#(\d+)|#x([\da-f]+));/gi, function (entity, decimal, hex) {
      var code = decimal ? parseInt(decimal, 10) : parseInt(hex, 16);
      // A number that is no character stays as it was written.
      if (decimal || hex) return code > 0x10FFFF || (code >= 0xD800 && code <= 0xDFFF) ? entity : String.fromCodePoint(code);
      return entities[entity] || entity;
    });
  }, okResult("e9"));
  add("e10", tabs.encode, "unicode-encode", "Unicode escape", function (s) { return convertToUnicode(s); });
  add("e11", tabs.encode, "unicode-decode", "Unicode unescape", function (s) { return convertFromUnicode(s); }, okResult("e11"));
  add("e12", tabs.encode, "rot13", "ROT13 encode/decode", function (s) { return new Rot13().encode(s); }, okResult("e12"));

  // Morse, JWT, JSON, Password
  // The library drops what is between two words, which Morse writes as a slash.
  const morseWords = (s, apart, turn, between) => s.split(apart).filter((word) => word.trim())
    .map((word) => turn(word, { space: " " })).join(between);
  add("morse1", tabs.morse, "morse-encode", "Morse encode", function (s) { return morseWords(s, /\s+/, xmorse.encode, " / "); });
  add("morse2", tabs.morse, "morse-decode", "Morse decode", function (s) { return morseWords(s, /[/\n]/, xmorse.decode, " "); });
  [
    ["jwt1", "jwt-encode", "Encode", function (s) { return customjwt.encode(s); }],
    ["jwt2", "jwt-decode", "Decode", function (s) { return customjwt.decode(s); }],
    ["jwt9", "jwt-sign", "Sign", function (s) { return customjwt.sign(s, $("#input-key").val()); }],
    ["jwt10", "jwt-sign-base64", "Sign, key in Base64", function (s) { return customjwt.signBase64(s, $("#input-key").val()); }],
    ["jwt3", "jwt-none-1", "alg: none", function (s) { return customjwt.none(s); }],
    ["jwt4", "jwt-none-2", "alg: NonE", function (s) { return customjwt.NonE(s); }],
    ["jwt5", "jwt-none-3", "alg: NONE", function (s) { return customjwt.NONE(s); }],
    ["jwt6", "jwt-jke", "jku", function (s) { return customjwt.JKU(s, $("#input-url").val()); }],
    ["jwt7", "jwt-x5u", "x5u", function (s) { return customjwt.X5U(s, $("#input-url").val()); }],
    ["jwt8", "jwt-kid", "kid", function (s) { return customjwt.KID(s, $("#input-url").val()); }],
  ].forEach(function (r) { add(r[0], tabs.jwt, r[1], r[2], r[3]); });
  add("json1", tabs.json, "json-beautifier", "JSON beautifier", function (s) { return customJson.jsonBeautifier(s); });
  add("json2", tabs.json, "json-dictBeautifier", "Dict beautifier", function (s) { return customJson.dictBeautifier(s); });
  add("p1", tabs.password, "password-strength", "Password strength", function (s) {
    var result = checkPasswordStrength(s);
    return "Strength: " + result.strength + "\nScore: " + result.score + "/6\nEntropy: " +
      result.entropy.bits + " bits (" + result.entropy.strength + ")\n\nSuggestions:\n" +
      result.feedback.map(function (item) { return "- " + item; }).join("\n");
  });

  // Base32 / Base45 / Base58
  add("e_base32_encode", tabs.encode, "base32-encode", "Base32 encode", function (s) { return base32Encode(s); });
  addResult("e_base32_decode", tabs.encode, "base32-decode", "Base32 decode", function (s) {
    try { return { value: base32Decode(s), success: true }; } catch (err) { return { value: "Invalid Base32 input", success: false }; }
  });
  add("e_base45_encode", tabs.encode, "base45-encode", "Base45 encode", function (s) { return base45Encode(s); });
  addResult("e_base45_decode", tabs.encode, "base45-decode", "Base45 decode", function (s) {
    try { return { value: base45Decode(s), success: true }; } catch (err) { return { value: "Invalid Base45 input", success: false }; }
  });
  add("e_base58_encode", tabs.encode, "base58-encode", "Base58 encode", function (s) {
    try { return base58Encode(stringToUint8Array(s)); } catch (err) { return "Error during Base58 encoding"; }
  });
  addResult("e_base58_decode", tabs.encode, "base58-decode", "Base58 decode", function (s) {
    try { return { value: bytesToUtf8String(base58Decode(s)), success: true }; } catch (err) { return { value: "Invalid Base58 input", success: false }; }
  });
  return elements;
}

var hasher = {
  ipcalc : new ipCalc(),
  tab : tabs.encode,
  copyGeneration : 0,
  elements: buildDecoderElements(),
  getElementById : function (id) {
    for (var i in this.elements) {
      if (this.elements[i].id == id) {
        return this.elements[i];
      }
    }
    return null;
  },
  /*
   */
  init : function () {
    this.render();

    for (var i in this.elements) {
      if (this.elements[i].tab == this.tab) {
        $("#"+this.elements[i].id+"-value").click(function (event) {
          var copyGeneration = ++hasher.copyGeneration;
          $("#output .note").hide();
          $("#output .element").removeClass("copied");
          var id = this.id.toString().replace("-value", "");
          var textarea = $("#"+id)[0];

          if (
            textarea &&
            (event.target === textarea || (textarea.contains && textarea.contains(event.target)))
          ) {
            return;
          }

          if ($("#"+id).val().length > 0) {
            copyToClipboard(id).then(function () {
              if (copyGeneration !== hasher.copyGeneration) return;
              // The row it came from lights up, so the copy shows where the eye is.
              $("#"+id+"-value").closest(".element").addClass("copied");
              $("#"+id+"-note").text("Copied").show("fast");
            }).catch(function () {
              if (copyGeneration !== hasher.copyGeneration) return;
              $("#"+id+"-note").text("Copy failed").show("fast");
            });
          }
        });
      }
    }

    autoScroll(document);
  },
  /*
   * Recalculate
   */
  update : function () {
    // Clipboard completions belong to the output and click that started them.
    this.copyGeneration++;
    $("#output .note").hide();
    $("#output .element").removeClass("copied");
    var input = $("#input-value").val();
    var password = $("#input-password").val();

    for (var i in this.elements) {
      this.elements[i].rows = 0;

      if (this.elements[i].tab == this.tab) {
        var result = decoderCalculateResult(this.elements[i], input, password);
        var value = result.value;
        var output = $("#"+this.elements[i].id);
        output.val(value);
        // Status belongs to this exact rendered value, never to speculative tab checks.
        if (output[0]) output[0].decoderResult = { value: output[0].value, success: result.success };

        var res = value.match(/(\n\r|\r\n|\n|\r)/g);
        var rows = 1;
        if (res != null && res.length != undefined) {
          rows = res.length + 1;
        }
        
        this.elements[i].rows = rows;
        $("#"+this.elements[i].id).attr("rows", rows);

        $("#"+this.elements[i].id+"-expand").text("").hide();

        if (this.elements[i].ruler != undefined) {
          $("#"+this.elements[i].id+"-ruler").html(this.ruler(value, this.elements[i].ruler));
        }
      }
    }

    autoScroll(document);
  },
  /*
   * 
   */

  render : function () {
    this.copyGeneration++;
    $("#output").html("");

    for (var i in this.elements) {
      if (this.elements[i].tab == this.tab) {
        var html = 
          '<div class="element">'+
            '<div>'+
              '<span id="'+this.elements[i].id+'-title" class="title">'+
                this.elements[i].title+
              '</span>'+
              '<span id="'+this.elements[i].id+'-expand" class="expand"></span>'+
              '<span id="'+this.elements[i].id+'-note" class="note"></span>'+
            '</div>'+
            '<div id="'+this.elements[i].id+'-value" class="value">'+
              '<textarea id="'+this.elements[i].id+'" aria-labelledby="'+this.elements[i].id+'-title" rows="1" readonly spellcheck="false" data-autosize="decoder"></textarea>';

              if (this.elements[i].ruler != undefined) {
                html += '<div id="'+this.elements[i].id+'-ruler" class="ruler"></div>';
              }

        html += 
            '</div>'+
          '</div>';
        $("#output").append(html);
      }
    }

    autoScroll(document);
  },
  
  /*
   * UI 업데이트 메서드
   */
  updateUI : function () {
    // 탭 활성화 상태 업데이트
    $("#tabs li").removeClass("on");
    for (var tabName in tabs) {
      if (tabs[tabName] == this.tab) {
        $("#" + tabName).addClass("on");
        break;
      }
    }
    
    // 선택적 필드 표시/숨김
    if (this.tab == tabs.hmac || this.tab == tabs.cipher) {
      $("#input-password-wrapper").show();
    } else {
      $("#input-password-wrapper").hide();
    }

    if (this.tab == tabs.jwt) {
      $("#input-key-wrapper").show();
      $("#input-url-wrapper").show();
    } else {
      $("#input-key-wrapper").hide();
      $("#input-url-wrapper").hide();
    }
    
    this.init();
    this.update();
  },
  
  /*
   * Symbol's numbers
   */
  ruler : function (value, type) {
    // Rendering tens of thousands of per-character <span> nodes stalls WKWebView on large inputs.
    if (!value || value.length > 2048) return "";
    var html = "";
    var length = value.length;

    if (type == -1) {
      for (var i = 0; i < value.length; i++) {
        html += '<span title="'+(length - i - 1)+'">&nbsp;</span>';
      }
    } else if (type == 2) {
      for (var j = 0; j < value.length; j += 2) {
        html += '<span title="'+(j / 2 + 1)+'">&nbsp;&nbsp;</span>';
      }
    } else {
      for (var k = 0; k < value.length; k++) {
        html += '<span title="'+(k + 1)+'">&nbsp;</span>';
      }
    }

    return html;
  }
}

// 유니코드 변환 함수
function convertToUnicode(str) {
  let result = '';
  for (let i = 0; i < str.length; i++) {
    result += '\\u' + str.charCodeAt(i).toString(16).padStart(4, '0');
  }
  return result;
}

function convertFromUnicode(str) {
  return str.replace(/\\u([0-9a-fA-F]{4})/g, (_, hex) => 
    String.fromCharCode(parseInt(hex, 16))
  );
}

// Password entropy calculation
function calculateEntropy(password) {
  let charset = 0;
  
  // Estimate entropy based on the character sets in use.
  if (/[a-z]/.test(password)) charset += 26;
  if (/[A-Z]/.test(password)) charset += 26;
  if (/[0-9]/.test(password)) charset += 10;
  if (/[^A-Za-z0-9]/.test(password)) charset += 32;
  
  // Entropy in bits (avoid Math.pow overflow to Infinity on long passwords)
  const entropy = charset > 0 && password.length > 0 ? password.length * Math.log2(charset) : 0;
  
  let strength = "Very weak";
  if (entropy >= 80) strength = "Very strong";
  else if (entropy >= 60) strength = "Strong";
  else if (entropy >= 40) strength = "Moderate";
  else if (entropy >= 20) strength = "Weak";
  
  return {
    bits: entropy.toFixed(2),
    strength: strength
  };
}

// Password strength scoring
function checkPasswordStrength(password) {
  let score = 0;
  let feedback = [];

  // Length
  if (password.length >= 8) score += 1;
  if (password.length >= 12) score += 1;
  
  // Uppercase
  if (/[A-Z]/.test(password)) score += 1;
  else feedback.push("Add at least one uppercase letter.");
  
  // Lowercase
  if (/[a-z]/.test(password)) score += 1;
  else feedback.push("Add at least one lowercase letter.");
  
  // Digits
  if (/[0-9]/.test(password)) score += 1;
  else feedback.push("Add at least one number.");
  
  // Symbols
  if (/[^A-Za-z0-9]/.test(password)) score += 1;
  else feedback.push("Add at least one special character.");

  let strength = "Very weak";
  if (score >= 5) strength = "Very strong";
  else if (score >= 4) strength = "Strong";
  else if (score >= 3) strength = "Moderate";
  else if (score >= 2) strength = "Weak";

  // Entropy
  const entropy = calculateEntropy(password);

  return {
    score: score,
    strength: strength,
    feedback: feedback,
    entropy: entropy
  };
}

// Base32 인코딩 함수
function base32Encode(input) {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  const bytes = utf8StringToBytes(input);
  let output = "";
  let buffer = 0;
  let bitsLeft = 0;

  for (let i = 0; i < bytes.length; i++) {
    buffer = (buffer << 8) | bytes[i];
    bitsLeft += 8;

    while (bitsLeft >= 5) {
      output += alphabet[(buffer >> (bitsLeft - 5)) & 31];
      bitsLeft -= 5;
    }
  }

  if (bitsLeft > 0) {
    output += alphabet[(buffer << (5 - bitsLeft)) & 31];
  }

  while (output.length % 8 !== 0) {
    output += "=";
  }

  return output;
}

// Base32 디코딩 함수
function base32Decode(input) {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  const normalized = input.toUpperCase().replace(/\s+/g, "").replace(/=+$/, "");
  // These symbol counts cannot encode whole bytes; do not silently truncate them.
  const remainder = normalized.length % 8;
  if (remainder === 1 || remainder === 3 || remainder === 6) {
    throw new Error("Invalid Base32 input");
  }
  let output = [];
  let buffer = 0;
  let bitsLeft = 0;

  for (let i = 0; i < normalized.length; i++) {
    const value = alphabet.indexOf(normalized[i]);
    if (value === -1) {
      throw new Error("Invalid Base32 input");
    }

    buffer = (buffer << 5) | value;
    bitsLeft += 5;

    if (bitsLeft >= 8) {
      output.push((buffer >> (bitsLeft - 8)) & 255);
      bitsLeft -= 8;
    }
  }

  return bytesToUtf8String(new Uint8Array(output));
}

// Base45 인코딩 함수
function base45Encode(input) {
  const BASE45_CHARS = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:';
  let output = '';
  const inputBytes = utf8StringToBytes(input);

  for (let i = 0; i < inputBytes.length; i += 2) {
    if (i + 1 < inputBytes.length) {
      // 2바이트 처리 -> 3개의 Base45 문자
      let value = (inputBytes[i] << 8) + inputBytes[i + 1];
      const e = Math.floor(value / (45 * 45));
      value %= (45 * 45);
      const d = Math.floor(value / 45);
      const c = value % 45;
      output += BASE45_CHARS[c] + BASE45_CHARS[d] + BASE45_CHARS[e];
    } else {
      // 1바이트 처리 -> 2개의 Base45 문자
      const value = inputBytes[i];
      const d = Math.floor(value / 45);
      const c = value % 45;
      output += BASE45_CHARS[c] + BASE45_CHARS[d];
    }
  }
  return output;
}

// Base45 디코딩 함수
function base45Decode(input) {
  const BASE45_CHARS = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:';
  const BASE45_MAP = {};
  for (let i = 0; i < BASE45_CHARS.length; i++) {
    BASE45_MAP[BASE45_CHARS[i]] = i;
  }

  let outputBytes = [];
  for (let i = 0; i < input.length; i += 3) {
    if (i + 2 < input.length) {
       // 3개의 Base45 문자 처리 -> 2바이트
      const c = BASE45_MAP[input[i]];
      const d = BASE45_MAP[input[i+1]];
      const e = BASE45_MAP[input[i+2]];
       if (c === undefined || d === undefined || e === undefined) {
         throw new Error("Invalid Base45 character");
       }
      const value = c + d * 45 + e * 45 * 45;
       if (value > 65535) { // 0xFFFF
            throw new Error("Invalid Base45 sequence (3 chars)");
        }
      outputBytes.push(value >> 8); // 상위 바이트
      outputBytes.push(value & 0xFF); // 하위 바이트
    } else if (i + 1 < input.length) {
      // 2개의 Base45 문자 처리 -> 1바이트
      const c = BASE45_MAP[input[i]];
      const d = BASE45_MAP[input[i+1]];
      if (c === undefined || d === undefined) {
          throw new Error("Invalid Base45 character");
      }
      const value = c + d * 45;
       if (value > 255) {
            throw new Error("Invalid Base45 sequence (2 chars)");
        }
      outputBytes.push(value);
    } else {
        // 입력 길이가 3 또는 2의 배수가 아닌 경우 오류
         if (input.length % 3 === 1) {
             throw new Error("Invalid Base45 input length");
         }
         // 길이가 0이거나 3의 배수, 2의 배수이면 정상 종료
    }
  }
  return bytesToUtf8String(new Uint8Array(outputBytes));
}

// Base58 관련 상수 및 헬퍼 함수
const BASE58_ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
const BASE58_MAP = {};
for (let i = 0; i < BASE58_ALPHABET.length; i++) {
    BASE58_MAP[BASE58_ALPHABET[i]] = BigInt(i);
}
const BASE = BigInt(58);
// The time grows with the square of the length: 60,000 characters took five
// seconds, for a form that is made for keys and addresses.
const BASE58_LIMIT = 10000;

// 문자열을 Uint8Array로 변환 (UTF-8 기준)
function stringToUint8Array(str) {
  return utf8StringToBytes(str);
}

// Base58 인코딩 함수 (입력: Uint8Array)
function base58Encode(buffer) {
    if (!buffer || buffer.length === 0) {
        return '';
    }

    if (buffer.length > BASE58_LIMIT) throw new Error("Too long for Base58");

    let num = BigInt(0);
    // 바이트 배열을 BigInt로 변환
    for (let i = 0; i < buffer.length; i++) {
        num = (num * BigInt(256)) + BigInt(buffer[i]);
    }

    let encoded = '';
    // BigInt를 58로 나누면서 나머지로 Base58 문자 생성
    while (num > 0) {
        const remainder = num % BASE;
        num = num / BASE;
        encoded = BASE58_ALPHABET[Number(remainder)] + encoded;
    }

    // 원본 데이터의 선행 0 바이트 처리 (Base58에서는 '1'로 표현)
    for (let i = 0; i < buffer.length && buffer[i] === 0; i++) {
        encoded = BASE58_ALPHABET[0] + encoded;
    }

    return encoded;
}

// Base58 디코딩 함수 (입력: Base58 문자열, 출력: Uint8Array)
function base58Decode(encoded) {
    if (!encoded || encoded.length === 0) {
        return new Uint8Array(0);
    }

    if (encoded.length > BASE58_LIMIT) throw new Error("Too long for Base58");

    let num = BigInt(0);
    let leadingZeros = 0;
    // Base58 문자열을 BigInt로 변환
    for (let i = 0; i < encoded.length; i++) {
        const char = encoded[i];
        const value = BASE58_MAP[char];

        if (value === undefined) {
            throw new Error('Invalid Base58 character: ' + char);
        }

        // 선행 '1' 개수 카운트 (0 바이트 개수)
        if (value === BigInt(0) && num === BigInt(0) && leadingZeros === i) {
            leadingZeros++;
        }

        num = (num * BASE) + value;
    }

    // BigInt를 바이트 배열로 변환
    const bytes = [];
    while (num > 0) {
        bytes.unshift(Number(num % BigInt(256))); // BigInt를 Number로 변환 시 주의 필요하나, 256 미만이므로 안전
        num = num / BigInt(256);
    }

    // 선행 0 바이트 추가
    for (let i = 0; i < leadingZeros; i++) {
        bytes.unshift(0);
    }

    return new Uint8Array(bytes);
}
