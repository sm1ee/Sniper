"use strict";

// Zero-dependency deterministic SplitMix64 PRNG + shrinker for Sniper's JS
// property-based test suite.
//
// Configure via:
//   SNIPER_PROP_SEED=42 SNIPER_PROP_CASES=512 node --test tests/prop-historical-bugs.test.cjs

const MASK64 = (1n << 64n) - 1n;

class PropRng {
  constructor(seed) {
    this.state = BigInt(seed) & MASK64;
  }

  static fromEnv(salt = 0) {
    const raw = process.env.SNIPER_PROP_SEED;
    const base = raw && /^\d+$/.test(raw) ? BigInt(raw) : 0x51a1be00cafebaben;
    return new PropRng((base + BigInt(salt) * 0x9e3779b97f4a7c15n) & MASK64);
  }

  nextU64() {
    this.state = (this.state + 0x9e3779b97f4a7c15n) & MASK64;
    let z = this.state;
    z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & MASK64;
    z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & MASK64;
    return (z ^ (z >> 31n)) & MASK64;
  }

  int(bound) {
    if (bound <= 0) return 0;
    return Number(this.nextU64() % BigInt(bound));
  }

  bool() {
    return (this.nextU64() & 1n) === 1n;
  }

  choose(arr) {
    return arr[this.int(arr.length)];
  }

  asciiToken(minLen, maxLen) {
    const alphabet = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
    const len = minLen + this.int(Math.max(0, maxLen - minLen) + 1);
    let out = "";
    for (let i = 0; i < len; i++) {
      out += alphabet[this.int(alphabet.length)];
    }
    return out;
  }

  arbitraryString(maxLen) {
    const pool = [
      "a", "Z", "0", "9", ".", "-", "_", "/", ":", "?", "#", "%", "@", "*",
      "[", "]", "{", "}", "(", ")", "<", ">", '"', "'", "\\", "\r", "\n", "\t",
      " ", "=", "&", ";", "!", "$", "`", "|", "~", "§", "한", "글", "é", "İ",
      "\u017f", "\u212a", "😀",
    ];
    const len = this.int(maxLen + 1);
    let out = "";
    for (let i = 0; i < len; i++) {
      out += pool[this.int(pool.length)];
    }
    return out;
  }
}

function propCases(defaultCount = 200) {
  const raw = process.env.SNIPER_PROP_CASES;
  const parsed = raw ? parseInt(raw, 10) : NaN;
  return Number.isFinite(parsed) && parsed > 0 ? parsed : defaultCount;
}

function shrinkString(str, stillFails) {
  let best = str;
  for (;;) {
    const chars = Array.from(best);
    if (chars.length <= 1) break;
    let improved = false;
    const mid = Math.floor(chars.length / 2);
    for (const candidate of [chars.slice(0, mid).join(""), chars.slice(mid).join("")]) {
      if (stillFails(candidate)) {
        best = candidate;
        improved = true;
        break;
      }
    }
    if (improved) continue;
    for (let i = 0; i < chars.length; i++) {
      const candidate = chars.slice(0, i).concat(chars.slice(i + 1)).join("");
      if (stillFails(candidate)) {
        best = candidate;
        improved = true;
        break;
      }
    }
    if (!improved) break;
  }
  return best;
}

module.exports = { PropRng, propCases, shrinkString };
