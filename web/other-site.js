// Try as another site: the dialog of Try ways around for a signed-in request,
// which goes out as the page of another site would send it. The server sends it,
// judges and lists what it found (src/access/other_site.rs). For a write the server is
// asked by OPTIONS first, and the person can leave the write itself out.
(function (root) {
  "use strict";

  // Such an answer is nobody's own.
  const isPublic = (type) => /^(image|font|audio|video)\/|^text\/css/i.test(type || "");
  const isAnswer = ({ status }) => status === 101 || status >= 200 && status < 300;
  const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE"];
  const fits = (row) => METHODS.includes(row?.method) && isAnswer(row) && !isPublic(row.content_type);

  // To what a check came to: the finding, or the request that shows it.
  function next({ finding, shown_by: row }, app) {
    if (finding) return [["Open in Findings", () => app.openFinding(finding)]];
    return row ? [["Open in HTTP", () => app.openRow(row)]] : [];
  }

  const KIND = {
    title: "Try as another site", start: "Try", path: "/api/access/other-site",
    line: ({ method, path }) => `${method} ${path}`,
    // Only a write is asked for before, as many times as `asks`.
    choice: { label: ({ asks, method }) => asks && `Leave the ${method} out`, asks: { ask_only: true } },
    changes: ({ asks, planned }) => planned > asks,
    sends: (plan) => {
      const { asks, planned, method, sign_in: name, goes } = plan;
      if (!asks) return root.SniperAround.sendsLine(plan);
      const then = planned > asks ? `, then the ${method} once` : "";
      return `OPTIONS ${asks === 1 ? "once" : `${asks} times`}${then} at most${name ? `, as ${name}` : ""}.${goes ? ` ${goes}` : ""}`;
    },
    lines: () => [],
    next,
  };

  const open = (app, id) => root.SniperAround.open(app, id, KIND);
  const api = { fits, next, open };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.SniperOtherSite = api;
})(typeof window !== "undefined" ? window : globalThis);
