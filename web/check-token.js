// Check token: the dialog of Try ways around for a GET or HEAD that a JWT signs
// in, which goes out with tokens that nobody signed. The server makes and sends
// them, judges and lists what it found (src/access/token.rs).
(function (root) {
  "use strict";

  // A row says it by itself, and the record of a Replay tab has its headers.
  const isOne = ({ value }) => /eyJ[\w-]+\.[\w-]+\.[\w-]/.test(value);
  const hasOne = (row) => row.has_jwt || (row.request?.headers || []).some(isOne);
  const fits = (row) => ["GET", "HEAD"].includes(row?.method) && row.status >= 200 && row.status < 300 && hasOne(row);

  const KIND = {
    title: "Check token", start: "Check", path: "/api/access/token",
    line: ({ method, path }) => `${method} ${path}`,
    // Another folder of the host can have another verifier, and nothing went out there.
    sentences: true,
    lines: ({ elsewhere }) => (elsewhere || []).map((it) => [it.says, it.request]),
    next: root.SniperOtherSite.next,
  };

  const open = (app, id) => root.SniperAround.open(app, id, KIND);
  const api = { fits, open };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperCheckToken = api;
})(typeof window !== "undefined" ? window : globalThis);
