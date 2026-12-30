// Try as another site: the dialog of Try ways around for a signed-in request,
// which goes out as the page of another site would send it. The server sends it,
// judges and lists what it found (src/access/other_site.rs).
(function (root) {
  "use strict";

  // Such an answer is nobody's own.
  const isPublic = (type) => /^(image|font|audio|video)\/|^text\/css/i.test(type || "");
  const isAnswer = ({ status }) => status === 101 || status >= 200 && status < 300;
  const fits = (row) => row?.method === "GET" && isAnswer(row) && !isPublic(row.content_type);

  // To what a check came to: the finding, or the request that shows it.
  function next({ finding, shown_by: row }, app) {
    if (finding) return [["Open in Findings", () => app.openFinding(finding)]];
    return row ? [["Open in HTTP", () => app.openRow(row)]] : [];
  }

  const KIND = {
    title: "Try as another site", start: "Try", path: "/api/access/other-site",
    line: ({ method, path }) => `${method} ${path}`,
    lines: () => [],
    next,
  };

  const open = (app, id) => root.SniperAround.open(app, id, KIND);
  const api = { fits, next, open };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperOtherSite = api;
})(typeof window !== "undefined" ? window : globalThis);
