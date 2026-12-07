(function () {
  "use strict";

  // ---------------------------------------------------------------------------
  // Localized chrome labels (tool/UI names stay English like the desktop app)
  // ---------------------------------------------------------------------------
  const SHARED_PRESETS = [
    { id: "http", label: "HTTP" },
    { id: "intercept", label: "Intercept" },
    { id: "replay", label: "Replay" },
    { id: "map", label: "Service Map" },
    { id: "fuzzer", label: "Fuzzer" },
    { id: "scan", label: "Active Scan" },
    { id: "tools", label: "JWT" },
  ];

  const I18N = {
    en: {
      liveLabel: "Live demo",
      hint: "Click any tab, edit a request, intercept traffic, fuzz payloads, or decode a JWT — all in your browser.",
      presets: SHARED_PRESETS,
      notice: "The demo runs on mock data, so its screens and behavior may differ from the real app.",
      notSimulated: "Not simulated in this demo. Available in the desktop app.",
      reset: "Reset",
      captionLeft: "LIVE DEMO",
      captionRight: "v0.4.6 · sample example.com traffic · runs entirely in your browser",
      toasts: {
        reset: "Demo workspace reset to initial sample traffic.",
        browserCaptured: "Simulated browser request captured in HTTP history.",
        browserIntercepted: "Intercept is ON — new request held in Intercept queue.",
        browserPaused: "Capturing is paused — request bypassed HTTP history.",
        forwarded: "Intercepted request forwarded and recorded in HTTP history.",
        dropped: "Intercepted request dropped.",
        copied: "Copied to clipboard.",
        sentReplay: "Loaded into Replay.",
        sentFuzzer: "Loaded into Fuzzer.",
        sentJwt: "JWT sent to Tools ▸ JWT.",
        scanDone: "Active Scan completed: 3 templates matched.",
        fuzzDone: "Fuzzer finished: quote payloads returned 500.",
        sessionCreated: "Created new local demo session.",
        rescanDone: "Passive rescan complete.",
      },
    },
    ko: {
      liveLabel: "Live demo",
      hint: "설치 없이 브라우저에서 바로 눌러 볼 수 있습니다. Intercept, Replay, Fuzzer, JWT 디코딩까지 동작합니다.",
      presets: SHARED_PRESETS,
      notice: "데모는 mock 데이터로 동작하므로 화면과 동작이 실제 앱과 다를 수 있습니다.",
      notSimulated: "이 데모에서는 동작하지 않습니다. 데스크톱 앱에서 사용할 수 있습니다.",
      reset: "Reset",
      captionLeft: "LIVE DEMO",
      captionRight: "v0.4.6 · 더미 example.com 트래픽 · 브라우저 안에서만 동작",
      toasts: {
        reset: "데모를 초기 상태로 되돌렸습니다.",
        browserCaptured: "브라우저 요청을 HTTP 히스토리에 캡처했습니다.",
        browserIntercepted: "Intercept가 켜져 있어 새 요청이 대기열에 잡혔습니다.",
        browserPaused: "Capturing이 꺼져 있어 히스토리에 저장되지 않았습니다.",
        forwarded: "수정한 요청을 Forward하고 HTTP 히스토리에 기록했습니다.",
        dropped: "대기 중이던 요청을 Drop했습니다.",
        copied: "클립보드에 복사했습니다.",
        sentReplay: "Replay 탭으로 보냈습니다.",
        sentFuzzer: "Fuzzer로 보냈습니다.",
        sentJwt: "JWT를 Tools ▸ JWT로 보냈습니다.",
        scanDone: "Active Scan 완료: 3개 템플릿이 매칭되었습니다.",
        fuzzDone: "Fuzzer 완료: 따옴표 payload에서 500 응답이 반환되었습니다.",
        sessionCreated: "새 데모 세션을 만들었습니다.",
        rescanDone: "Passive 재스캔이 완료되었습니다.",
      },
    },
    ja: {
      liveLabel: "Live demo",
      hint: "インストール不要でブラウザ上で直接操作できます。Intercept、Replay、Fuzzer、JWTデコードまで動作します。",
      presets: SHARED_PRESETS,
      notice: "デモはモックデータで動作しているため、画面や動作が実際のアプリと異なる場合があります。",
      notSimulated: "このデモでは動作しません。デスクトップアプリで利用できます。",
      reset: "Reset",
      captionLeft: "LIVE DEMO",
      captionRight: "v0.4.6 · サンプル example.com トラフィック · ブラウザ内のみで動作",
      toasts: {
        reset: "デモを初期状態にリセットしました。",
        browserCaptured: "ブラウザリクエストを HTTP 履歴にキャプチャしました。",
        browserIntercepted: "Intercept が ON のため、新しいリクエストをキューで保留しました。",
        browserPaused: "Capturing が一時停止中のため、履歴には記録されませんでした。",
        forwarded: "編集したリクエストを Forward し、HTTP 履歴に記録しました。",
        dropped: "保留中のリクエストを Drop しました。",
        copied: "クリップボードにコピーしました。",
        sentReplay: "Replay タブに読み込みました。",
        sentFuzzer: "Fuzzer に読み込みました。",
        sentJwt: "JWT を Tools ▸ JWT へ送りました。",
        scanDone: "Active Scan 完了: 3 件のテンプレートが一致しました。",
        fuzzDone: "Fuzzer 完了: クォート payload で 500 応答が返りました。",
        sessionCreated: "新しいデモセッションを作成しました。",
        rescanDone: "Passive 再スキャンが完了しました。",
      },
    },
    "zh-cn": {
      liveLabel: "Live demo",
      hint: "无需安装，直接在浏览器里点击标签体验 Intercept、Replay、Fuzzer 和 JWT 解码。",
      presets: SHARED_PRESETS,
      notice: "演示使用模拟数据，界面和行为可能与实际应用有所不同。",
      notSimulated: "此演示未模拟该功能，请在桌面应用中使用。",
      reset: "Reset",
      captionLeft: "LIVE DEMO",
      captionRight: "v0.4.6 · 示例 example.com 流量 · 全部在浏览器本地运行",
      toasts: {
        reset: "演示工作区已重置为初始状态。",
        browserCaptured: "模拟浏览器请求已捕获到 HTTP 历史。",
        browserIntercepted: "Intercept 已开启，新请求已进入拦截队列。",
        browserPaused: "Capturing 已暂停，未写入 HTTP 历史。",
        forwarded: "已 Forward 请求并记录到 HTTP 历史。",
        dropped: "已 Drop 拦截中的请求。",
        copied: "已复制到剪贴板。",
        sentReplay: "已发送到 Replay。",
        sentFuzzer: "已发送到 Fuzzer。",
        sentJwt: "JWT 已发送到 Tools ▸ JWT。",
        scanDone: "Active Scan 完成：命中 3 个模板。",
        fuzzDone: "Fuzzer 完成：引号类 payload 返回 500。",
        sessionCreated: "已创建新的演示会话。",
        rescanDone: "Passive 重新扫描完成。",
      },
    },
    es: {
      liveLabel: "Live demo",
      hint: "Pruébalo en tu navegador sin instalar nada: inspecciona peticiones, usa Intercept, Replay, Fuzzer y decodifica JWT.",
      presets: SHARED_PRESETS,
      notice: "La demo usa datos simulados, así que sus pantallas y su comportamiento pueden diferir de la app real.",
      notSimulated: "No se simula en esta demo. Disponible en la app de escritorio.",
      reset: "Reset",
      captionLeft: "LIVE DEMO",
      captionRight: "v0.4.6 · tráfico de ejemplo de example.com · todo corre en tu navegador",
      toasts: {
        reset: "Demo restaurada al estado inicial.",
        browserCaptured: "Petición simulada capturada en el historial HTTP.",
        browserIntercepted: "Intercept activo: nueva petición retenida en la cola.",
        browserPaused: "Capturing en pausa: la petición no se guardó en el historial.",
        forwarded: "Petición reenviada (Forward) y registrada en el historial HTTP.",
        dropped: "Petición interceptada descartada (Drop).",
        copied: "Copiado al portapapeles.",
        sentReplay: "Cargado en Replay.",
        sentFuzzer: "Cargado en Fuzzer.",
        sentJwt: "JWT enviado a Tools ▸ JWT.",
        scanDone: "Active Scan completado: 3 plantillas coincidieron.",
        fuzzDone: "Fuzzer finalizado: los payloads con comillas devolvieron 500.",
        sessionCreated: "Nueva sesión de demo creada.",
        rescanDone: "Reescaneo Passive completado.",
      },
    },
  };

  function getLangKey() {
    const raw = (document.documentElement.lang || "en").toLowerCase();
    if (raw.startsWith("ko")) return "ko";
    if (raw.startsWith("ja")) return "ja";
    if (raw.startsWith("zh")) return "zh-cn";
    if (raw.startsWith("es")) return "es";
    return "en";
  }

  // ---------------------------------------------------------------------------
  // Helpers: escaping, scope matching, HTTP formatting, Hex dump, JWT, crypto
  // ---------------------------------------------------------------------------
  function esc(str) {
    return String(str ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function normalizeHost(raw) {
    let h = String(raw || "").trim().toLowerCase();
    h = h.replace(/^[a-z]+:\/\//, "").replace(/^\/\//, "");
    h = h.split("/")[0].split("?")[0].split("#")[0];
    if (h.startsWith("[")) {
      const end = h.indexOf("]");
      if (end > 0) h = h.slice(1, end);
    } else if (h.includes(":")) {
      h = h.split(":")[0];
    }
    return h.replace(/\.+$/, "");
  }

  function hostMatchesPattern(host, pattern) {
    const h = normalizeHost(host);
    const p = normalizeHost(pattern);
    if (!p) return false;
    if (p.startsWith("*.") && !p.slice(2).includes("*")) {
      const suf = p.slice(2);
      return h === suf || h.endsWith("." + suf);
    }
    if (!p.includes("*")) return h === p;
    const escaped = p.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*");
    return new RegExp("^" + escaped + "$").test(h);
  }

  function isHostInScope(host, scope) {
    const inc = scope.include || [];
    const exc = scope.exclude || [];
    if (exc.some((p) => hostMatchesPattern(host, p))) return false;
    if (!inc.length) return true;
    return inc.some((p) => hostMatchesPattern(host, p));
  }

  function formatRawHttp(isReq, obj) {
    const firstLine = isReq
      ? `${obj.method} ${obj.path} ${obj.version || "HTTP/1.1"}`
      : `${obj.version || "HTTP/1.1"} ${obj.status}`;
    const hdrs = (obj.headers || []).map(([k, v]) => `${k}: ${v}`).join("\n");
    return obj.body ? `${firstLine}\n${hdrs}\n\n${obj.body}` : `${firstLine}\n${hdrs}`;
  }

  function prettyBody(body, headers) {
    if (!body) return "";
    const ct = (headers || []).find(([k]) => k.toLowerCase() === "content-type")?.[1] || "";
    if (ct.includes("json") || body.trim().startsWith("{") || body.trim().startsWith("[")) {
      try {
        return JSON.stringify(JSON.parse(body), null, 2);
      } catch (_) {}
    }
    return body;
  }

  function toHexDump(text) {
    const bytes = new TextEncoder().encode(text || "");
    const lines = [];
    for (let offset = 0; offset < bytes.length; offset += 16) {
      const chunk = bytes.slice(offset, offset + 16);
      const addr = offset.toString(16).padStart(6, "0");
      const hex = Array.from(chunk, (b) => b.toString(16).padStart(2, "0")).join(" ").padEnd(47, " ");
      const ascii = Array.from(chunk, (b) => (b >= 32 && b <= 126 ? String.fromCharCode(b) : ".")).join("");
      lines.push(`${addr}  ${hex}  ${ascii}`);
    }
    return lines.join("\n") || "000000  (empty)";
  }

  function highlightMatch(html, query) {
    if (!query) return html;
    const q = esc(query).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const re = new RegExp(q, "gi");
    return html.replace(/(<[^>]+>)|([^<]+)/g, (_, tag, text) =>
      tag ? tag : text.replace(re, (hit) => `<span class="sd-tok-hit">${hit}</span>`)
    );
  }

  function highlightExactToken(html, token) {
    if (!token) return html;
    const t = esc(token).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const re = new RegExp(t, "g");
    return html.replace(/(<[^>]+>)|([^<]+)/g, (_, tag, text) =>
      tag ? tag : text.replace(re, (hit) => `<span class="sd-tok-hit">${hit}</span>`)
    );
  }

  function renderCodeLines(text, { mode = "pretty", isReq = true, search = "", highlightLine = 0, highlightToken = "" } = {}) {
    if (mode === "hex") {
      const hex = toHexDump(text);
      return hex
        .split("\n")
        .map((line, i) => {
          const content = highlightMatch(esc(line), search);
          return `<div class="sd-code-line"><span class="sd-ln">${i + 1}</span><span class="sd-lc">${content}</span></div>`;
        })
        .join("");
    }
    const lines = (text || "").split("\n");
    let inBody = false;
    return lines
      .map((line, idx) => {
        const lineNo = idx + 1;
        if (line === "") inBody = true;
        let rendered;
        if (mode === "raw") {
          rendered = esc(line);
        } else if (idx === 0) {
          if (isReq) {
            const parts = line.split(" ");
            rendered = `<span class="sd-tok-method">${esc(parts[0] || "")}</span> ${esc(parts[1] || "")} <span class="sd-tok-ver">${esc(parts.slice(2).join(" "))}</span>`;
          } else {
            const parts = line.split(" ");
            rendered = `<span class="sd-tok-ver">${esc(parts[0] || "")}</span> <strong>${esc(parts.slice(1).join(" "))}</strong>`;
          }
        } else if (!inBody && line.includes(":")) {
          const sep = line.indexOf(":");
          const name = line.slice(0, sep);
          const safeVal = esc(line.slice(sep + 1));
          const styledVal = /https?:\/\//.test(safeVal)
            ? safeVal.replace(/(https?:\/\/[^\s,;"'<>]+)/g, '<span class="sd-tok-url">$1</span>')
            : safeVal;
          rendered = `<span class="sd-tok-hdr">${esc(name)}</span>:${styledVal}`;
        } else if (inBody) {
          // Subtle JSON coloring
          rendered = esc(line)
            .replace(/(&quot;[^&]+?&quot;)(\s*:)/g, '<span class="sd-tok-key">$1</span>$2')
            .replace(/(:\s*)(&quot;[^&]*?&quot;)/g, '$1<span class="sd-tok-str">$2</span>')
            .replace(/(:\s*)(-?\d+(?:\.\d+)?)/g, '$1<span class="sd-tok-num">$2</span>');
        } else {
          rendered = esc(line);
        }
        if (highlightToken && line.includes(highlightToken)) {
          rendered = highlightExactToken(rendered, highlightToken);
        }
        if (search) {
          rendered = highlightMatch(rendered, search);
        }
        const hiClass = highlightLine && lineNo === highlightLine ? " is-highlight" : "";
        return `<div class="sd-code-line${hiClass}"><span class="sd-ln">${lineNo}</span><span class="sd-lc">${rendered || " "}</span></div>`;
      })
      .join("");
  }

  function b64UrlEncode(str) {
    const bytes = new TextEncoder().encode(str);
    let bin = "";
    bytes.forEach((b) => (bin += String.fromCharCode(b)));
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function b64UrlDecode(seg) {
    try {
      const padded = seg.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((seg.length + 3) % 4);
      const bin = atob(padded);
      const bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0));
      return new TextDecoder().decode(bytes);
    } catch (_) {
      return null;
    }
  }

  function parseJwt(token) {
    const trimmed = (token || "").trim().replace(/^Bearer\s+/i, "");
    const parts = trimmed.split(".");
    if (parts.length < 2) return null;
    const hStr = b64UrlDecode(parts[0]);
    const pStr = b64UrlDecode(parts[1]);
    if (!hStr || !pStr) return null;
    try {
      const header = JSON.parse(hStr);
      const payload = JSON.parse(pStr);
      const mkNone = (alg) => {
        const nh = Object.assign({}, header, { alg });
        return `${b64UrlEncode(JSON.stringify(nh))}.${parts[1]}.`;
      };
      return {
        header,
        payload,
        sig: parts[2] || "",
        none: mkNone("none"),
        NonE: mkNone("NonE"),
        NONE: mkNone("NONE"),
      };
    } catch (_) {
      return null;
    }
  }

  function extractJwtFromRequest(req) {
    const auth = (req.headers || []).find(([k]) => k.toLowerCase() === "authorization")?.[1] || "";
    const m = auth.match(/eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*/);
    return m ? m[0] : null;
  }

  function crc32Hex(str) {
    const bytes = new TextEncoder().encode(str || "");
    let crc = 0xffffffff;
    for (let i = 0; i < bytes.length; i++) {
      crc ^= bytes[i];
      for (let j = 0; j < 8; j++) {
        crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1));
      }
    }
    return ((crc ^ 0xffffffff) >>> 0).toString(16).padStart(8, "0");
  }

  async function computeHashes(str) {
    const data = new TextEncoder().encode(str || "");
    const out = { CRC32: crc32Hex(str) };
    if (window.crypto && window.crypto.subtle) {
      for (const alg of ["SHA-1", "SHA-256", "SHA-384", "SHA-512"]) {
        try {
          const buf = await window.crypto.subtle.digest(alg, data);
          out[alg] = Array.from(new Uint8Array(buf), (b) => b.toString(16).padStart(2, "0")).join("");
        } catch (_) {
          out[alg] = "(unavailable in non-HTTPS context)";
        }
      }
    } else {
      out["SHA-256"] = "(requires Web Crypto API / HTTPS or localhost)";
    }
    return out;
  }

  // ---------------------------------------------------------------------------
  // Synthetic example.com Dataset (matches Sniper v0.4.x screenshots 100%)
  // ---------------------------------------------------------------------------
  const SAMPLE_JWT =
    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9." +
    "eyJzdWIiOiJ1c2VyXzEwNDIiLCJuYW1lIjoiQWxleCBNb3JnYW4iLCJyb2xlIjoiY3VzdG9tZXIiLCJpc3MiOiJodHRwczovL2F1dGguZXhhbXBsZS5vcmciLCJhdWQiOiJzaG9wIiwiaWF0IjoxNzk1NzAwMDAwLCJleHAiOjE3OTU3MDM2MDB9." +
    "c2lnbmF0dXJlX3N5bnRoZXRpY19leGFtcGxlX3Rva2Vu";

  function buildInitialState() {
    const shopTransactions = [
      {
        id: 18,
        host: "api.example.com",
        method: "GET",
        path: "/v1/products/42",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:02",
        durationMs: 28,
        req: {
          method: "GET",
          path: "/v1/products/42",
          headers: [
            ["host", "api.example.com"],
            ["accept", "application/json"],
            ["origin", "https://www.example.com"],
            ["referer", "https://www.example.com/products/42"],
          ],
          body: "",
        },
        res: {
          status: 200,
          headers: [
            ["content-type", "application/json; charset=utf-8"],
            ["server", "nginx/1.25.3"],
            ["x-powered-by", "Express"],
            ["cache-control", "public, max-age=60"],
          ],
          body: JSON.stringify({ id: 42, name: "Trail Runner", price: 64.99, stock: 18, currency: "USD" }),
        },
      },
      {
        id: 20,
        host: "api.example.com",
        method: "GET",
        path: "/v1/reviews?product_id=42",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:03",
        durationMs: 31,
        req: {
          method: "GET",
          path: "/v1/reviews?product_id=42",
          headers: [
            ["host", "api.example.com"],
            ["accept", "application/json"],
            ["origin", "https://www.example.com"],
          ],
          body: "",
        },
        res: {
          status: 200,
          headers: [
            ["content-type", "application/json; charset=utf-8"],
            ["server", "nginx/1.25.3"],
          ],
          body: JSON.stringify({ product_id: 42, count: 2, average: 4.8, items: [{ rating: 5, text: "Great grip on wet trails." }] }),
        },
      },
      {
        id: 22,
        host: "www.example.com",
        method: "GET",
        path: "/search?q=trail+runner",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:04",
        durationMs: 41,
        req: {
          method: "GET",
          path: "/search?q=trail+runner",
          headers: [
            ["host", "www.example.com"],
            ["accept", "text/html,application/xhtml+xml"],
            ["cookie", "session=sess_9b21f04a"],
          ],
          body: "",
        },
        res: {
          status: 200,
          headers: [
            ["content-type", "text/html; charset=utf-8"],
            ["x-powered-by", "Next.js"],
            ["set-cookie", "session=sess_9b21f04a; Path=/; HttpOnly"],
          ],
          body: '<!doctype html><html><head><title>Search: trail runner</title><script src="https://static.example.net/assets/app.js"></script></head><body><h1>1 result for trail runner</h1></body></html>',
        },
      },
      {
        id: 24,
        host: "www.example.com",
        method: "GET",
        path: "/login",
        status: 302,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:05",
        durationMs: 14,
        req: {
          method: "GET",
          path: "/login",
          headers: [["host", "www.example.com"], ["accept", "text/html"]],
          body: "",
        },
        res: {
          status: 302,
          headers: [
            ["location", "https://auth.example.org/authorize?client_id=shop&response_type=code&redirect_uri=https%3A%2F%2Fwww.example.com%2Fcallback"],
            ["content-length", "0"],
          ],
          body: "",
        },
      },
      {
        id: 26,
        host: "auth.example.org",
        method: "GET",
        path: "/authorize?client_id=shop&response_type=code&redirect_uri=https%3A%2F%2Fwww.example.com%2Fcallback",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:06",
        durationMs: 36,
        req: {
          method: "GET",
          path: "/authorize?client_id=shop&response_type=code&redirect_uri=https%3A%2F%2Fwww.example.com%2Fcallback",
          headers: [["host", "auth.example.org"], ["accept", "text/html"]],
          body: "",
        },
        res: {
          status: 200,
          headers: [
            ["content-type", "text/html; charset=utf-8"],
            ["x-auth-provider", "Keycloak"],
          ],
          body: '<form method="POST" action="/login"><input name="email" value="alex@example.com"><button>Sign in</button></form>',
        },
      },
      {
        id: 28,
        host: "auth.example.org",
        method: "POST",
        path: "/login",
        status: 302,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:07",
        durationMs: 52,
        req: {
          method: "POST",
          path: "/login",
          headers: [
            ["host", "auth.example.org"],
            ["content-type", "application/x-www-form-urlencoded"],
          ],
          body: "email=alex%40example.com&csrf=tok_7a8c2e19",
        },
        res: {
          status: 302,
          headers: [
            ["location", "https://www.example.com/callback?code=SplxIOBeZQQYbYS6WxSbIA&state=q8Zr2nL0"],
            ["set-cookie", "auth_sid=kc_88f12; Path=/; HttpOnly; SameSite=Lax"],
          ],
          body: "",
        },
      },
      {
        id: 30,
        host: "www.example.com",
        method: "GET",
        path: "/callback?code=SplxIOBeZQQYbYS6WxSbIA&state=q8Zr2nL0",
        status: 302,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:08",
        durationMs: 29,
        req: {
          method: "GET",
          path: "/callback?code=SplxIOBeZQQYbYS6WxSbIA&state=q8Zr2nL0",
          headers: [["host", "www.example.com"], ["cookie", "session=sess_9b21f04a"]],
          body: "",
        },
        res: {
          status: 302,
          headers: [
            ["location", "/account"],
            ["set-cookie", "session=sess_auth_44d91; Path=/; HttpOnly"],
          ],
          body: "",
        },
      },
      {
        id: 32,
        host: "www.example.com",
        method: "GET",
        path: "/account",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:09",
        durationMs: 24,
        req: {
          method: "GET",
          path: "/account",
          headers: [["host", "www.example.com"], ["cookie", "session=sess_auth_44d91"]],
          body: "",
        },
        res: {
          status: 200,
          headers: [
            ["content-type", "text/html; charset=utf-8"],
            ["x-powered-by", "Next.js"],
          ],
          body: "<!doctype html><html><body><h1>Alex Morgan</h1><p>Active cart ready.</p></body></html>",
        },
      },
      {
        id: 34,
        host: "api.example.com",
        method: "GET",
        path: "/v1/me",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:10",
        durationMs: 19,
        req: {
          method: "GET",
          path: "/v1/me",
          headers: [
            ["host", "api.example.com"],
            ["authorization", `Bearer ${SAMPLE_JWT}`],
            ["origin", "https://www.example.com"],
          ],
          body: "",
        },
        res: {
          status: 200,
          headers: [
            ["content-type", "application/json; charset=utf-8"],
            ["access-control-allow-origin", "https://www.example.com"],
            ["access-control-allow-credentials", "true"],
          ],
          body: JSON.stringify({ sub: "user_1042", name: "Alex Morgan", role: "customer", tier: "standard" }),
        },
      },
      {
        id: 36,
        host: "api.example.com",
        method: "OPTIONS",
        path: "/v1/cart",
        status: 204,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:11",
        durationMs: 7,
        req: {
          method: "OPTIONS",
          path: "/v1/cart",
          headers: [
            ["host", "api.example.com"],
            ["origin", "https://www.example.com"],
            ["access-control-request-method", "POST"],
            ["access-control-request-headers", "authorization, content-type"],
          ],
          body: "",
        },
        res: {
          status: 204,
          headers: [
            ["access-control-allow-origin", "https://www.example.com"],
            ["access-control-allow-methods", "GET, POST, OPTIONS"],
            ["access-control-allow-credentials", "true"],
          ],
          body: "",
        },
      },
      {
        id: 38,
        host: "api.example.com",
        method: "POST",
        path: "/v1/cart",
        status: 201,
        modified: false,
        tag: "amber",
        note: "Check whether negative quantity or coupon stacking bypasses subtotal.",
        time: "11:45:12",
        durationMs: 43,
        req: {
          method: "POST",
          path: "/v1/cart",
          headers: [
            ["accept-encoding", "identity"],
            ["host", "api.example.com"],
            ["user-agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36"],
            ["accept", "application/json, text/plain, */*"],
            ["origin", "https://www.example.com"],
            ["referer", "https://www.example.com/products/42"],
            ["content-type", "application/json"],
            ["authorization", `Bearer ${SAMPLE_JWT}`],
            ["content-length", "56"],
          ],
          body: JSON.stringify({ product_id: 42, quantity: 2, coupon: "WELCOME10" }, null, 2),
        },
        res: {
          status: 201,
          headers: [
            ["date", "Thu, 26 Nov 2026 02:45:05 GMT"],
            ["content-type", "application/json; charset=utf-8"],
            ["server", "nginx/1.25.3"],
            ["x-powered-by", "Express"],
            ["x-request-id", "req_6697673741"],
            ["access-control-allow-origin", "https://www.example.com"],
            ["access-control-allow-credentials", "true"],
            ["vary", "Origin"],
            ["location", "/v1/cart/cart_8f2c41"],
            ["content-length", "243"],
          ],
          body: JSON.stringify(
            {
              cart_id: "cart_8f2c41",
              items: [{ product_id: 42, name: "Trail Runner", quantity: 2, unit_price: 64.99 }],
              subtotal: 129.98,
              discount: 13.0,
              total: 116.98,
              currency: "USD",
            },
            null,
            2
          ),
        },
      },
      {
        id: 39,
        host: "static.example.net",
        method: "GET",
        path: "/assets/app.js.map",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "11:45:13",
        durationMs: 18,
        req: {
          method: "GET",
          path: "/assets/app.js.map",
          headers: [["host", "static.example.net"], ["accept", "*/*"]],
          body: "",
        },
        res: {
          status: 200,
          headers: [
            ["content-type", "application/json"],
            ["server", "Caddy"],
          ],
          body: JSON.stringify({ version: 3, file: "app.js", sources: ["src/cart.ts", "src/checkout.ts"] }),
        },
      },
      {
        id: 41,
        host: "admin.example.com",
        method: "GET",
        path: "/actuator/health",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "11:52:16",
        durationMs: 42,
        req: {
          method: "GET",
          path: "/actuator/health",
          headers: [
            ["host", "admin.example.com"],
            ["user-agent", "Mozilla/5.0 (compatible; Sniper/0.4.6)"],
            ["accept", "*/*"],
            ["accept-language", "en"],
          ],
          body: "",
        },
        res: {
          status: 200,
          headers: [
            ["date", "Thu, 26 Nov 2026 02:52:16 GMT"],
            ["content-type", "application/vnd.spring-boot.actuator.v3+json"],
            ["x-application-context", "admin-console:prod:8080"],
            ["content-length", "218"],
          ],
          body: JSON.stringify(
            {
              status: "UP",
              components: {
                db: { status: "UP", details: { database: "PostgreSQL" } },
                diskSpace: { status: "UP" },
              },
            },
            null,
            2
          ),
        },
      },
      {
        id: 42,
        host: "admin.example.com",
        method: "GET",
        path: "/actuator/env",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "11:52:15",
        durationMs: 75,
        req: {
          method: "GET",
          path: "/actuator/env",
          headers: [
            ["host", "admin.example.com"],
            ["user-agent", "Mozilla/5.0 (compatible; Sniper/0.4.6)"],
            ["accept", "*/*"],
          ],
          body: "",
        },
        res: {
          status: 200,
          headers: [
            ["content-type", "application/vnd.spring-boot.actuator.v3+json"],
            ["x-application-context", "admin-console:prod:8080"],
          ],
          body: JSON.stringify(
            {
              activeProfiles: ["prod"],
              propertySources: [
                { name: "systemEnvironment", properties: { INTERNAL_DB_HOST: { value: "10.24.8.14" } } },
              ],
            },
            null,
            2
          ),
        },
      },
    ];

    const shopFindings = [
      {
        id: "f1",
        txId: 41,
        severity: "INFO",
        category: "nuclei",
        title: "Spring Boot Health Actuator Panel - Detect",
        host: "admin.example.com",
        path: "/actuator/health",
        time: "11:52:16",
        evidenceLabel: "Response line 9 · Body",
        evidenceText: "Spring Boot Health Actuator panel was detected.",
        highlightToken: '"components"',
      },
      {
        id: "f2",
        txId: 42,
        severity: "MEDIUM",
        category: "disclosure",
        title: "Internal IP address detected in response",
        host: "admin.example.com",
        path: "/actuator/env",
        time: "11:52:15",
        evidenceLabel: "Response line 8 · Body",
        evidenceText: "Private RFC1918 address 10.24.8.14 exposed in actuator environment.",
        highlightToken: "10.24.8.14",
      },
      {
        id: "f3",
        txId: 42,
        severity: "LOW",
        category: "nuclei",
        title: "Springboot Env Actuator - Detect",
        host: "admin.example.com",
        path: "/actuator/env",
        time: "11:52:15",
        evidenceLabel: "Response line 6 · Body",
        evidenceText: "Spring Boot /actuator/env propertySources returned HTTP 200.",
        highlightToken: "propertySources",
      },
      {
        id: "f4",
        txId: 22,
        severity: "MEDIUM",
        category: "cookie",
        title: "Cookie 'session' missing Secure flag",
        host: "www.example.com",
        path: "/search?q=trail+runner",
        time: "11:45:04",
        evidenceLabel: "Response line 4 · Header",
        evidenceText: "Set-Cookie header sets session cookie without Secure attribute.",
        highlightToken: "session=sess_9b21f04a",
      },
      {
        id: "f5",
        txId: 38,
        severity: "LOW",
        category: "header",
        title: "Server version and X-Powered-By disclosed",
        host: "api.example.com",
        path: "/v1/cart",
        time: "11:45:12",
        evidenceLabel: "Response line 5 · Header",
        evidenceText: "Response advertises nginx/1.25.3 and Express.",
        highlightToken: "Express",
      },
      {
        id: "f6",
        txId: 39,
        severity: "LOW",
        category: "disclosure",
        title: "JavaScript source map publicly reachable",
        host: "static.example.net",
        path: "/assets/app.js.map",
        time: "11:45:13",
        evidenceLabel: "Response line 5 · Body",
        evidenceText: "Source map exposes original TypeScript source layout.",
        highlightToken: "src/checkout.ts",
      },
      {
        id: "f7",
        txId: 32,
        severity: "LOW",
        category: "header",
        title: "Missing Content-Security-Policy",
        host: "www.example.com",
        path: "/account",
        time: "11:45:09",
        evidenceLabel: "Response · Headers",
        evidenceText: "HTML page response does not define a Content-Security-Policy header.",
        highlightToken: "text/html",
      },
    ];

    const bankTransactions = [
      {
        id: 10,
        host: "bank.example.org",
        method: "GET",
        path: "/api/accounts",
        status: 200,
        modified: false,
        tag: "",
        note: "",
        time: "10:12:04",
        durationMs: 26,
        req: {
          method: "GET",
          path: "/api/accounts",
          headers: [["host", "bank.example.org"], ["cookie", "bank_sid=bk_7741a"]],
          body: "",
        },
        res: {
          status: 200,
          headers: [["content-type", "application/json"], ["strict-transport-security", "max-age=31536000"]],
          body: JSON.stringify({ accounts: [{ id: "chk-01", balance: 4280.5, currency: "USD" }] }, null, 2),
        },
      },
      {
        id: 12,
        host: "bank.example.org",
        method: "POST",
        path: "/api/transfers/preview",
        status: 200,
        modified: false,
        tag: "blue",
        note: "Verify IDOR on from_account parameter.",
        time: "10:12:18",
        durationMs: 39,
        req: {
          method: "POST",
          path: "/api/transfers/preview",
          headers: [
            ["host", "bank.example.org"],
            ["content-type", "application/json"],
            ["cookie", "bank_sid=bk_7741a"],
          ],
          body: JSON.stringify({ from_account: "chk-01", to_account: "sav-09", amount: 150.0 }, null, 2),
        },
        res: {
          status: 200,
          headers: [["content-type", "application/json"]],
          body: JSON.stringify({ fee: 0, net_amount: 150.0, approved: true }, null, 2),
        },
      },
    ];

    const sessions = [
      {
        id: "shop-checkout",
        name: "Shop checkout",
        group: "Pinned",
        port: 18958,
        active: true,
        cli: false,
        diskSize: "1.2 MB",
        lastCapture: "Nov 26, 11:57:10",
        scope: { include: ["*.example.com", "auth.example.org"], exclude: ["static.example.net"] },
        transactions: shopTransactions,
        findings: shopFindings,
      },
      {
        id: "shop-admin",
        name: "Shop admin",
        group: "Shop",
        port: 18081,
        active: true,
        cli: false,
        diskSize: "412 KB",
        lastCapture: "Nov 26, 11:52:22",
        scope: { include: ["admin.example.com"], exclude: [] },
        transactions: shopTransactions.filter((t) => t.host === "admin.example.com"),
        findings: shopFindings.filter((f) => f.host === "admin.example.com"),
      },
      {
        id: "api-review",
        name: "API review",
        group: "Shop",
        port: null,
        active: false,
        cli: true,
        diskSize: "288 KB",
        lastCapture: "Nov 26, 11:45:12",
        scope: { include: ["api.example.com"], exclude: [] },
        transactions: shopTransactions.filter((t) => t.host === "api.example.com"),
        findings: shopFindings.filter((f) => f.host === "api.example.com"),
      },
      {
        id: "bank-web",
        name: "Bank web",
        group: "Bank",
        port: 18084,
        active: true,
        cli: false,
        diskSize: "194 KB",
        lastCapture: "Nov 26, 10:12:18",
        scope: { include: ["bank.example.org"], exclude: [] },
        transactions: bankTransactions,
        findings: [
          {
            id: "fb1",
            txId: 12,
            severity: "LOW",
            category: "misconfig",
            title: "Missing Cache-Control on transfer preview",
            host: "bank.example.org",
            path: "/api/transfers/preview",
            time: "10:12:18",
            evidenceLabel: "Response · Headers",
            evidenceText: "Sensitive financial preview lacks Cache-Control: no-store.",
            highlightToken: "application/json",
          },
        ],
      },
    ];

    return {
      sessions,
      activeSessionId: "shop-checkout",
      sidebarCollapsed: window.innerWidth <= 860,
      topTab: "capture", // scope | capture | map | scan | replay | fuzzer | tools | session
      captureSub: "http", // intercept | http | replace | findings
      mapSub: "origins", // origins | flow
      toolsSub: "jwt", // jwt | encode | hash | json
      // HTTP view state
      httpSearch: "",
      httpMethod: "ALL",
      httpInScope: false,
      httpFindingsOnly: false,
      capturing: true,
      httpSortKey: "id",
      httpSortDir: "desc",
      selectedTxId: 38,
      reqMode: "pretty",
      resMode: "pretty",
      reqSearch: "",
      resSearch: "",
      notesOpen: false,
      // Intercept state
      interceptEnabled: true,
      interceptInScope: true,
      interceptQueue: [
        {
          id: "int-1",
          host: "api.example.com",
          method: "POST",
          path: "/v1/cart",
          time: "11:49:41",
          raw: [
            "POST /v1/cart HTTP/1.1",
            "host: api.example.com",
            "origin: https://www.example.com",
            "content-type: application/json",
            `authorization: Bearer ${SAMPLE_JWT}`,
            "",
            '{"product_id": 43, "quantity": 1, "coupon": "WELCOME10"}',
          ].join("\n"),
        },
      ],
      selectedInterceptId: "int-1",
      // Replace rules
      replaceRules: [
        { id: "r1", enabled: true, scope: "request", search: "WELCOME10", replace: "VIP25", note: "Upgrade coupon on cart posts" },
        { id: "r2", enabled: false, scope: "request", search: "role=customer", replace: "role=admin", note: "Probe role escalation" },
      ],
      // Findings state
      findingSev: "ALL",
      findingCat: "ALL",
      findingSearch: "",
      findingInScope: false,
      selectedFindingId: "f1",
      // Map state
      mapZoom: 0.92,
      mapSearch: "",
      mapInScope: false,
      mapSelectedOrigin: "www.example.com",
      mapInspectorTab: "apis",
      mapEpMethod: "ALL",
      mapEpSearch: "",
      mapLinks: { api: true, nav: true, scripts: false },
      // Scan state
      scanTargets: "https://admin.example.com",
      scanUpdateDaily: true,
      scanAutoScan: false,
      scanRunning: false,
      scanSent: 128,
      scanTotal: 131,
      scanMatchedOnly: true,
      scanResults: [
        { id: "s1", txId: 41, status: 200, method: "GET", path: "/", template: "springboot-x-application-context", timeMs: 38, matched: true },
        { id: "s2", txId: 41, status: 200, method: "GET", path: "/actuator/health", template: "springboot-health", timeMs: 42, matched: true },
        { id: "s3", txId: 42, status: 200, method: "GET", path: "/actuator/env", template: "springboot-env", timeMs: 75, matched: true },
      ],
      selectedScanId: "s2",
      // Replay state
      replayTabs: [
        {
          id: "rt-1",
          name: "Cart total check",
          pinned: true,
          scheme: "HTTPS",
          host: "api.example.com",
          port: 443,
          version: "HTTP/1.1",
          rawReq: [
            "POST /v1/cart HTTP/1.1",
            "host: api.example.com",
            "origin: https://www.example.com",
            "content-type: application/json",
            `authorization: Bearer ${SAMPLE_JWT}`,
            "",
            JSON.stringify({ product_id: 42, quantity: 2, coupon: "WELCOME10" }, null, 2),
          ].join("\n"),
          history: [
            {
              status: 201,
              durationMs: 43,
              res: {
                status: 201,
                headers: [
                  ["content-type", "application/json; charset=utf-8"],
                  ["server", "nginx/1.25.3"],
                  ["x-powered-by", "Express"],
                  ["location", "/v1/cart/cart_8f2c41"],
                ],
                body: JSON.stringify(
                  {
                    cart_id: "cart_8f2c41",
                    items: [{ product_id: 42, name: "Trail Runner", quantity: 2, unit_price: 64.99 }],
                    subtotal: 129.98,
                    discount: 13.0,
                    total: 116.98,
                    currency: "USD",
                  },
                  null,
                  2
                ),
              },
            },
          ],
          historyIdx: 0,
        },
      ],
      activeReplayTabId: "rt-1",
      replayResMode: "pretty",
      replayReqMode: "pretty",
      replayReqSearch: "",
      replayResSearch: "",
      // Fuzzer state
      fuzzScheme: "HTTPS",
      fuzzHost: "api.example.com",
      fuzzRawReq: [
        "GET /v1/orders?page=§1§ HTTP/1.1",
        "host: api.example.com",
        "accept: application/json",
        `authorization: Bearer ${SAMPLE_JWT}`,
      ].join("\n"),
      fuzzPayloads: [
        "1",
        "2",
        "0",
        "-1",
        "1'",
        '1"',
        "' OR '1'='1",
        "1 OR 1=1",
        "abc",
        "999999",
        "null",
        "../etc/passwd",
        "${7*7}",
        "{{7*7}}",
        '"><svg>',
        "true",
      ].join("\n"),
      fuzzRunning: false,
      fuzzSortKey: "status",
      fuzzSortDir: "desc",
      fuzzResults: [
        { idx: 6, payload: "1'", status: 500, durationMs: 60, bytes: 196, txHash: "6460bd1c", body: '{"error":"SQLITE_ERROR: near \\"\\\'\\": syntax error","query":"SELECT * FROM orders OFFSET 1\'"}' },
        { idx: 7, payload: '1"', status: 500, durationMs: 75, bytes: 197, txHash: "56bac981", body: '{"error":"SQLITE_ERROR: unrecognized token","query":"SELECT * FROM orders OFFSET 1\\""}' },
        { idx: 8, payload: "' OR '1'='1", status: 500, durationMs: 67, bytes: 205, txHash: "97cb27ae", body: '{"error":"SQLITE_ERROR: syntax error near OR","trace":"orders.repository.ts:44"}' },
        { idx: 15, payload: '"><svg>', status: 500, durationMs: 55, bytes: 202, txHash: "116548aa", body: '{"error":"Unexpected character in numeric offset","input":"\\"><svg>"}' },
        { idx: 4, payload: "-1", status: 400, durationMs: 58, bytes: 105, txHash: "2be6b3d6", body: '{"error":"page must be >= 1"}' },
        { idx: 9, payload: "1 OR 1=1", status: 400, durationMs: 47, bytes: 105, txHash: "05957802", body: '{"error":"page must be an integer"}' },
        { idx: 1, payload: "1", status: 200, durationMs: 31, bytes: 318, txHash: "1a904f21", body: '{"page":1,"items":[{"order_id":"ord_101","total":116.98}]}' },
        { idx: 2, payload: "2", status: 200, durationMs: 29, bytes: 184, txHash: "7c311a08", body: '{"page":2,"items":[]}' },
      ],
      selectedFuzzIdx: 6,
      // Tools state
      toolsJwtInput: SAMPLE_JWT,
      toolsEncodeInput: '{"role":"customer","coupon":"WELCOME10"}',
      toolsHashInput: "sniper-example-payload",
      toolsHashes: null,
      toolsJsonInput: '{"cart_id":"cart_8f2c41","quantity":2,"coupon":"WELCOME10","total":116.98}',
      // Scope tester
      scopeTestHost: "api.example.com",
      // Event log
      eventsOpen: false,
      events: [
        { time: "11:45:12", tag: "CAPTURE", msg: "Recorded POST https://api.example.com/v1/cart (201, 43 ms)" },
        { time: "11:52:16", tag: "SCAN", msg: "Active scan https://admin.example.com matched 3 templates" },
      ],
      simCounter: 0,
      nextTxId: 44,
    };
  }

  // ---------------------------------------------------------------------------
  // Synthetic HTTP responder (powers Replay, Intercept Forward, Open Browser, Fuzzer)
  // ---------------------------------------------------------------------------
  function parseRawRequestText(rawText, fallbackHost) {
    const normalized = String(rawText || "").replace(/\r\n/g, "\n");
    const splitIdx = normalized.indexOf("\n\n");
    const head = splitIdx >= 0 ? normalized.slice(0, splitIdx) : normalized;
    const body = splitIdx >= 0 ? normalized.slice(splitIdx + 2) : "";
    const lines = head.split("\n").filter((l, i) => i === 0 || l.trim().length > 0);
    const reqLine = (lines[0] || "GET / HTTP/1.1").trim().split(/\s+/);
    const method = (reqLine[0] || "GET").toUpperCase();
    const path = reqLine[1] || "/";
    const version = reqLine[2] || "HTTP/1.1";
    const headers = [];
    let host = fallbackHost || "api.example.com";
    for (let i = 1; i < lines.length; i++) {
      const idx = lines[i].indexOf(":");
      if (idx > 0) {
        const k = lines[i].slice(0, idx).trim();
        const v = lines[i].slice(idx + 1).trim();
        headers.push([k, v]);
        if (k.toLowerCase() === "host" && v) host = v;
      }
    }
    return { method, path, version, host, headers, body };
  }

  function simulateUpstreamResponse(parsedReq) {
    const startMs = 19 + ((parsedReq.path.length * 7 + parsedReq.body.length) % 44);
    const hdr = (name) => parsedReq.headers.find(([k]) => k.toLowerCase() === name.toLowerCase())?.[1] || "";
    const auth = hdr("authorization");
    const p = parsedReq.path;

    if (p.startsWith("/v1/cart") && parsedReq.method === "POST") {
      if (!auth) {
        return {
          status: 401,
          durationMs: 14,
          headers: [["content-type", "application/json"], ["www-authenticate", 'Bearer realm="shop"']],
          body: JSON.stringify({ error: "missing_authorization", message: "Bearer token required for /v1/cart" }, null, 2),
        };
      }
      let payload;
      try {
        payload = JSON.parse(parsedReq.body || "{}");
      } catch (err) {
        return {
          status: 400,
          durationMs: 12,
          headers: [["content-type", "application/json"]],
          body: JSON.stringify({ error: "invalid_json", detail: String(err.message || err) }, null, 2),
        };
      }
      const unitPrice = payload.product_id === 43 ? 89.0 : 64.99;
      const productName = payload.product_id === 43 ? "Alpine Pack" : "Trail Runner";
      const qty = Number(payload.quantity ?? 1);
      if (!Number.isFinite(qty) || qty === 0) {
        return {
          status: 400,
          durationMs: 16,
          headers: [["content-type", "application/json"]],
          body: JSON.stringify({ error: "invalid_quantity", message: "quantity must be a non-zero number" }, null, 2),
        };
      }
      const subtotal = +(unitPrice * qty).toFixed(2);
      const coupon = String(payload.coupon || "").toUpperCase();
      const rate = coupon === "VIP25" ? 0.25 : coupon === "WELCOME10" ? 0.1 : coupon === "ADMIN50" ? 0.5 : 0;
      const discount = +(subtotal * rate).toFixed(2);
      const total = +(subtotal - discount).toFixed(2);
      const warning = qty < 0 ? "Negative quantity accepted (business logic flaw!)" : undefined;
      return {
        status: 201,
        durationMs: startMs,
        headers: [
          ["date", new Date().toUTCString()],
          ["content-type", "application/json; charset=utf-8"],
          ["server", "nginx/1.25.3"],
          ["x-powered-by", "Express"],
          ["location", `/v1/cart/cart_${Math.abs(qty * 913 + 81).toString(16)}`],
        ],
        body: JSON.stringify(
          {
            cart_id: `cart_${Math.abs(qty * 913 + 81).toString(16)}`,
            items: [{ product_id: payload.product_id || 42, name: productName, quantity: qty, unit_price: unitPrice }],
            coupon_applied: rate > 0 ? coupon : null,
            subtotal,
            discount,
            total,
            currency: "USD",
            ...(warning ? { note: warning } : {}),
          },
          null,
          2
        ),
      };
    }

    if (p.startsWith("/v1/me")) {
      const jwt = parseJwt(auth);
      if (!jwt) {
        return {
          status: 401,
          durationMs: 15,
          headers: [["content-type", "application/json"]],
          body: JSON.stringify({ error: "unauthorized", message: "Provide a valid Bearer JWT" }, null, 2),
        };
      }
      const algNone = String(jwt.header.alg || "").toLowerCase() === "none";
      return {
        status: algNone ? 403 : 200,
        durationMs: startMs,
        headers: [["content-type", "application/json; charset=utf-8"], ["server", "nginx/1.25.3"]],
        body: JSON.stringify(
          algNone
            ? { error: "rejected_alg_none", message: "Server rejected unsigned JWT (alg: none)" }
            : { sub: jwt.payload.sub || "user_1042", name: jwt.payload.name || "Alex Morgan", role: jwt.payload.role || "customer" },
          null,
          2
        ),
      };
    }

    if (p.startsWith("/v1/orders")) {
      const m = p.match(/[?&]page=([^&]*)/);
      const val = m ? decodeURIComponent(m[1]) : "1";
      if (/['"<>]/.test(val)) {
        return {
          status: 500,
          durationMs: 52 + (val.length % 25),
          headers: [["content-type", "application/json"], ["server", "nginx/1.25.3"]],
          body: JSON.stringify({ error: `SQLITE_ERROR: near "${val.slice(0, 12)}": syntax error`, trace: "orders.repository.ts:44" }, null, 2),
        };
      }
      const n = Number(val);
      if (!Number.isInteger(n) || n < 1) {
        return {
          status: 400,
          durationMs: 38 + (val.length % 19),
          headers: [["content-type", "application/json"]],
          body: JSON.stringify({ error: "page must be a positive integer", received: val }, null, 2),
        };
      }
      return {
        status: 200,
        durationMs: 26 + (n % 15),
        headers: [["content-type", "application/json"]],
        body: JSON.stringify({ page: n, items: n === 1 ? [{ order_id: "ord_101", total: 116.98 }] : [] }, null, 2),
      };
    }

    if (p.startsWith("/actuator/health")) {
      return {
        status: 200,
        durationMs: 34,
        headers: [["content-type", "application/vnd.spring-boot.actuator.v3+json"], ["x-application-context", "admin-console:prod:8080"]],
        body: JSON.stringify({ status: "UP", components: { db: { status: "UP" }, diskSpace: { status: "UP" } } }, null, 2),
      };
    }

    return {
      status: 200,
      durationMs: startMs,
      headers: [["content-type", "application/json; charset=utf-8"], ["server", "nginx/1.25.3"]],
      body: JSON.stringify({ ok: true, method: parsedReq.method, host: parsedReq.host, path: parsedReq.path }, null, 2),
    };
  }

  // ---------------------------------------------------------------------------
  // Mount Interactive Demo
  // ---------------------------------------------------------------------------
  function mountDemo(root) {
    const lang = getLangKey();
    const t = I18N[lang] || I18N.en;
    let state = buildInitialState();
    let toastTimer = null;
    let fuzzTimer = null;
    let scanTimer = null;

    function activeSession() {
      return state.sessions.find((s) => s.id === state.activeSessionId) || state.sessions[0];
    }

    function nowClock() {
      const d = new Date();
      return [d.getHours(), d.getMinutes(), d.getSeconds()].map((n) => String(n).padStart(2, "0")).join(":");
    }

    function pushEvent(tag, msg) {
      state.events.unshift({ time: nowClock(), tag, msg });
      if (state.events.length > 30) state.events.pop();
    }

    function showToast(msg) {
      const el = root.querySelector(".sd-toast");
      if (!el) return;
      el.textContent = msg;
      el.classList.add("is-visible");
      clearTimeout(toastTimer);
      toastTimer = setTimeout(() => el.classList.remove("is-visible"), 2600);
    }

    function applyReplaceRules(rawText) {
      let out = rawText;
      let changed = false;
      for (const rule of state.replaceRules) {
        if (rule.enabled && rule.search && out.includes(rule.search)) {
          out = out.split(rule.search).join(rule.replace);
          changed = true;
        }
      }
      return { raw: out, changed };
    }

    function copyText(text) {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(() => showToast(t.toasts.copied)).catch(() => {});
      } else {
        showToast(t.toasts.copied);
      }
    }

    function sendTxToReplay(tx) {
      const rawReq = formatRawHttp(true, tx.req);
      const tabId = "rt-" + Date.now();
      state.replayTabs.push({
        id: tabId,
        name: `${tx.method} ${tx.path.slice(0, 18)}`,
        pinned: false,
        scheme: "HTTPS",
        host: tx.host,
        port: 443,
        version: "HTTP/1.1",
        rawReq,
        history: [{ status: tx.status, durationMs: tx.durationMs || 32, res: tx.res }],
        historyIdx: 0,
      });
      state.activeReplayTabId = tabId;
      state.topTab = "replay";
      pushEvent("REPLAY", `Loaded #${tx.id} ${tx.method} ${tx.path} into Replay`);
      render();
      showToast(t.toasts.sentReplay);
    }

    function sendTxToFuzzer(tx) {
      let path = tx.path;
      if (path.includes("=")) {
        const idx = path.indexOf("=");
        const amp = path.indexOf("&", idx);
        const end = amp > 0 ? amp : path.length;
        path = path.slice(0, idx + 1) + "§" + path.slice(idx + 1, end) + "§" + path.slice(end);
      } else {
        path = path + "?probe=§1§";
      }
      const copyReq = Object.assign({}, tx.req, { path });
      state.fuzzHost = tx.host;
      state.fuzzRawReq = formatRawHttp(true, copyReq);
      state.topTab = "fuzzer";
      pushEvent("FUZZER", `Loaded #${tx.id} ${tx.host}${tx.path} into Fuzzer`);
      render();
      showToast(t.toasts.sentFuzzer);
    }

    function simulateBrowserTraffic() {
      const sess = activeSession();
      const samples = [
        {
          host: "api.example.com",
          method: "POST",
          path: "/v1/cart",
          body: '{"product_id": 43, "quantity": 1, "coupon": "WELCOME10"}',
        },
        {
          host: "api.example.com",
          method: "GET",
          path: "/v1/orders?page=1",
          body: "",
        },
        {
          host: "api.example.com",
          method: "GET",
          path: "/v1/me",
          body: "",
        },
        {
          host: "admin.example.com",
          method: "GET",
          path: "/actuator/health",
          body: "",
        },
      ];
      const pick = samples[state.simCounter++ % samples.length];
      const headers = [
        ["host", pick.host],
        ["origin", "https://www.example.com"],
        ["accept", "application/json"],
        ["authorization", `Bearer ${SAMPLE_JWT}`],
      ];
      if (pick.body) headers.push(["content-type", "application/json"]);
      const raw0 = formatRawHttp(true, { method: pick.method, path: pick.path, headers, body: pick.body });
      const inScope = isHostInScope(pick.host, sess.scope);

      if (state.interceptEnabled && (!state.interceptInScope || inScope)) {
        const id = "int-" + Date.now();
        state.interceptQueue.push({
          id,
          host: pick.host,
          method: pick.method,
          path: pick.path,
          time: nowClock(),
          raw: raw0,
        });
        state.selectedInterceptId = id;
        state.topTab = "capture";
        state.captureSub = "intercept";
        pushEvent("INTERCEPT", `Held ${pick.method} https://${pick.host}${pick.path}`);
        render();
        showToast(t.toasts.browserIntercepted);
        return;
      }

      if (!state.capturing) {
        pushEvent("PROXY", `Passed through ${pick.method} ${pick.path} (capturing paused)`);
        render();
        showToast(t.toasts.browserPaused);
        return;
      }

      const replaced = applyReplaceRules(raw0);
      const parsed = parseRawRequestText(replaced.raw, pick.host);
      const simRes = simulateUpstreamResponse(parsed);
      const newTx = {
        id: state.nextTxId++,
        host: parsed.host,
        method: parsed.method,
        path: parsed.path,
        status: simRes.status,
        modified: replaced.changed,
        tag: replaced.changed ? "amber" : "",
        note: replaced.changed ? "Modified by active Replace rule." : "",
        time: nowClock(),
        durationMs: simRes.durationMs,
        req: { method: parsed.method, path: parsed.path, headers: parsed.headers, body: parsed.body },
        res: { status: simRes.status, headers: simRes.headers, body: simRes.body },
      };
      sess.transactions.push(newTx);
      sess.lastCapture = "Just now · " + newTx.time;
      state.selectedTxId = newTx.id;
      state.topTab = "capture";
      state.captureSub = "http";
      pushEvent("CAPTURE", `Captured #${newTx.id} ${newTx.method} ${newTx.host}${newTx.path} (${newTx.status})`);
      render();
      showToast(t.toasts.browserCaptured);
    }

    function runFuzzer() {
      if (state.fuzzRunning) return;
      const payloads = state.fuzzPayloads
        .split("\n")
        .map((l) => l.trimEnd())
        .filter((l) => l.length > 0);
      if (!payloads.length) return;
      state.fuzzRunning = true;
      state.fuzzResults = [];
      state.selectedFuzzIdx = null;
      pushEvent("FUZZER", `Started Sniper attack (${payloads.length} payloads) on ${state.fuzzHost}`);
      render();

      let i = 0;
      const step = () => {
        if (i >= payloads.length) {
          state.fuzzRunning = false;
          if (state.fuzzResults.length) {
            state.fuzzSortKey = "status";
            state.fuzzSortDir = "desc";
            const sorted = getSortedFuzzResults();
            state.selectedFuzzIdx = sorted[0].idx;
          }
          pushEvent("FUZZER", `Completed ${payloads.length} requests`);
          render();
          showToast(t.toasts.fuzzDone);
          return;
        }
        const payload = payloads[i];
        const substituted = state.fuzzRawReq.includes("§")
          ? state.fuzzRawReq.replace(/§[^§]*§/g, payload)
          : state.fuzzRawReq;
        const parsed = parseRawRequestText(substituted, state.fuzzHost);
        const simRes = simulateUpstreamResponse(parsed);
        const hash = crc32Hex(`${i}:${payload}:${simRes.status}`);
        state.fuzzResults.push({
          idx: i + 1,
          payload,
          status: simRes.status,
          durationMs: simRes.durationMs,
          bytes: simRes.body.length,
          txHash: hash,
          body: simRes.body,
          rawReq: substituted,
        });
        i++;
        render();
        fuzzTimer = setTimeout(step, 55);
      };
      step();
    }

    function runActiveScan() {
      if (state.scanRunning) return;
      state.scanRunning = true;
      state.scanSent = 0;
      state.scanResults = [];
      pushEvent("SCAN", `Started Active Scan against ${state.scanTargets.trim() || "https://admin.example.com"}`);
      render();

      const steps = [
        { sent: 32, add: { id: "s1", txId: 41, status: 200, method: "GET", path: "/", template: "springboot-x-application-context", timeMs: 38, matched: true } },
        { sent: 76, add: { id: "s2", txId: 41, status: 200, method: "GET", path: "/actuator/health", template: "springboot-health", timeMs: 42, matched: true } },
        { sent: 128, add: { id: "s3", txId: 42, status: 200, method: "GET", path: "/actuator/env", template: "springboot-env", timeMs: 75, matched: true } },
      ];
      let idx = 0;
      const tick = () => {
        if (idx >= steps.length) {
          state.scanRunning = false;
          state.selectedScanId = "s2";
          pushEvent("SCAN", "Active Scan completed: 128 of 131 sent · 3 matched");
          render();
          showToast(t.toasts.scanDone);
          return;
        }
        state.scanSent = steps[idx].sent;
        state.scanResults.push(steps[idx].add);
        state.selectedScanId = steps[idx].add.id;
        idx++;
        render();
        scanTimer = setTimeout(tick, 240);
      };
      scanTimer = setTimeout(tick, 180);
    }

    function getFilteredTransactions(sess) {
      const q = state.httpSearch.trim().toLowerCase();
      const findingTxIds = new Set(sess.findings.map((f) => f.txId));
      const rows = sess.transactions.filter((tx) => {
        if (state.httpMethod !== "ALL" && tx.method !== state.httpMethod) return false;
        if (state.httpInScope && !isHostInScope(tx.host, sess.scope)) return false;
        if (state.httpFindingsOnly && !findingTxIds.has(tx.id)) return false;
        if (q) {
          const hay = `${tx.id} ${tx.host} ${tx.method} ${tx.path} ${tx.status} ${tx.req.body} ${tx.res.body} ${tx.note}`.toLowerCase();
          if (!hay.includes(q)) return false;
        }
        return true;
      });
      const dir = state.httpSortDir === "asc" ? 1 : -1;
      rows.sort((a, b) => {
        const av = a[state.httpSortKey];
        const bv = b[state.httpSortKey];
        if (typeof av === "number" && typeof bv === "number") return (av - bv) * dir;
        return String(av).localeCompare(String(bv)) * dir;
      });
      return rows;
    }

    function getSortedFuzzResults() {
      const dir = state.fuzzSortDir === "asc" ? 1 : -1;
      return [...state.fuzzResults].sort((a, b) => {
        const k = state.fuzzSortKey;
        const av = a[k];
        const bv = b[k];
        if (typeof av === "number" && typeof bv === "number") return (av - bv) * dir || a.idx - b.idx;
        return String(av).localeCompare(String(bv)) * dir;
      });
    }

    function currentPresetId() {
      if (state.topTab === "capture") return state.captureSub === "intercept" ? "intercept" : "http";
      if (state.topTab === "map") return "map";
      return state.topTab;
    }

    function openPreset(id, shouldScroll) {
      clearTimeout(fuzzTimer);
      clearTimeout(scanTimer);
      state.fuzzRunning = false;
      state.scanRunning = false;
      if (id === "http") {
        state.topTab = "capture";
        state.captureSub = "http";
      } else if (id === "intercept") {
        state.topTab = "capture";
        state.captureSub = "intercept";
        state.interceptEnabled = true;
      } else if (id === "findings") {
        state.topTab = "capture";
        state.captureSub = "findings";
      } else if (id === "replace") {
        state.topTab = "capture";
        state.captureSub = "replace";
      } else if (id === "map") {
        state.topTab = "map";
        state.mapSub = "origins";
      } else if (id === "flow") {
        state.topTab = "map";
        state.mapSub = "flow";
      } else if (id === "scan") {
        state.topTab = "scan";
      } else if (id === "replay") {
        state.topTab = "replay";
      } else if (id === "fuzzer") {
        state.topTab = "fuzzer";
      } else if (id === "tools") {
        state.topTab = "tools";
        state.toolsSub = "jwt";
      } else if (id === "session") {
        state.topTab = "session";
      } else if (id === "scope") {
        state.topTab = "scope";
      }
      render();
      if (shouldScroll) {
        root.scrollIntoView({ behavior: "smooth", block: "start" });
      }
    }

    // -------------------------------------------------------------------------
    // View Renderers
    // -------------------------------------------------------------------------
    function renderSidebar(sess) {
      const folderIcon =
        '<svg class="sd-folder-icon" viewBox="0 0 16 16" aria-hidden="true"><path d="M1.75 3.5h4.1l1.4 1.5h7v7.75a.75.75 0 0 1-.75.75H2.5a.75.75 0 0 1-.75-.75z" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"/><path d="M1.75 7h12.5" stroke="currentColor" stroke-width="1.2"/></svg>';
      const sessionRow = (s) => {
        const isAct = s.id === sess.id;
        const dot = s.cli
          ? `<span class="sd-sess-dot is-cli" title="Created by CLI">✳</span>`
          : `<span class="sd-sess-dot${s.active ? "" : " is-idle"}"></span>`;
        const sub = s.scope.include.join(", ") || "all hosts";
        return `
            <button type="button" class="sd-session-row${isAct ? " is-active" : ""}" data-act="select-session" data-id="${esc(s.id)}">
              ${dot}
              <span class="sd-sess-name">${esc(s.name)}</span>
              <span class="sd-sess-port">${s.port ? ":" + s.port : ""}</span>
              <span class="sd-sess-sub">${esc(sub)}</span>
            </button>`;
      };
      // Laid out as the app's list is: pinned sessions on top, then a Sessions
      // section whose groups are folders with their own + and Default last.
      let listHtml = "";
      const pinned = state.sessions.filter((s) => s.group === "Pinned");
      if (pinned.length) {
        listHtml += `<div class="sd-section-label">Pinned <span aria-hidden="true">▾</span></div>`;
        listHtml += pinned.map(sessionRow).join("");
      }
      listHtml += `<div class="sd-section-label">Sessions <span aria-hidden="true">▾</span></div>`;
      for (const g of ["Shop", "Bank", "Default"]) {
        const items = state.sessions.filter((s) => s.group === g);
        listHtml += `<div class="sd-group-label">${folderIcon}<span class="sd-group-name">${esc(g)}</span><button type="button" class="sd-group-add" data-act="new-session" data-group="${esc(g)}" title="New session in ${esc(g)}" aria-label="New session in ${esc(g)}">+</button></div>`;
        listHtml += `<div class="sd-group-items">${items.map(sessionRow).join("")}</div>`;
      }
      return `
        <aside class="sd-sidebar" aria-label="Sessions">
          <div class="sd-sidebar-actions">
            <button type="button" class="sd-side-action" data-act="new-session">+ New session</button>
            <button type="button" class="sd-sidebar-close" data-act="close-sidebar" title="Close sessions sidebar" aria-label="Close sessions sidebar">×</button>
          </div>
          <div class="sd-side-list-head">
            <span>List</span>
            <button type="button" class="sd-side-icon-btn${state.topTab === "session" ? " is-active" : ""}" data-act="top-tab" data-tab="session" title="Session Overview">Overview</button>
          </div>
          <div class="sd-sessions-scroll">${listHtml}</div>
        </aside>`;
    }

    function renderCaptureHttp(sess) {
      const rows = getFilteredTransactions(sess);
      let sel = rows.find((r) => r.id === state.selectedTxId) || rows[rows.length - 1] || null;
      if (sel) state.selectedTxId = sel.id;
      const sortArrow = (key) => (state.httpSortKey === key ? (state.httpSortDir === "asc" ? " ↑" : " ↓") : "");

      const tbody = rows.length
        ? rows
            .map((tx) => {
              const mClass =
                tx.method === "GET"
                  ? "sd-m-get"
                  : tx.method === "POST"
                  ? "sd-m-post"
                  : tx.method === "OPTIONS"
                  ? "sd-m-opt"
                  : tx.method === "DELETE"
                  ? "sd-m-del"
                  : "sd-m-put";
              const sClass =
                tx.status >= 500
                  ? "sd-st-5xx"
                  : tx.status >= 400
                  ? "sd-st-4xx"
                  : tx.status >= 300
                  ? "sd-st-3xx"
                  : "sd-st-2xx";
              const tagCls = tx.tag ? ` tag-${tx.tag}` : "";
              const selCls = sel && sel.id === tx.id ? " is-selected" : "";
              return `<tr class="${tagCls}${selCls}" data-act="select-tx" data-id="${tx.id}">
                <td>${tx.id}</td>
                <td>${esc(tx.host)}</td>
                <td class="${mClass}">${esc(tx.method)}</td>
                <td title="${esc(tx.path)}">${esc(tx.path)}</td>
                <td>${tx.modified ? '<span class="sd-mod-pill">Edited</span>' : ""}</td>
                <td class="${sClass}">${tx.status}</td>
              </tr>`;
            })
            .join("")
        : `<tr><td colspan="6" style="padding:20px;text-align:center;color:var(--sd-dim)">No matching requests. Try clearing filters or clicking "Open browser".</td></tr>`;

      const reqText = sel
        ? formatRawHttp(true, Object.assign({}, sel.req, { body: state.reqMode === "pretty" ? prettyBody(sel.req.body, sel.req.headers) : sel.req.body }))
        : "";
      const resText = sel
        ? formatRawHttp(false, Object.assign({}, sel.res, { body: state.resMode === "pretty" ? prettyBody(sel.res.body, sel.res.headers) : sel.res.body }))
        : "";
      const jwtInSel = sel ? extractJwtFromRequest(sel.req) : null;

      const notesDrawer =
        state.notesOpen && sel
          ? `<div class="sd-notes-drawer">
              <div style="font-weight:600;color:var(--sd-text)">Notes · #${sel.id}</div>
              <div class="sd-meta-text">Row color tag</div>
              <div class="sd-color-row">
                ${[
                  ["", "#333"],
                  ["amber", "#c99646"],
                  ["red", "#cd555f"],
                  ["green", "#50be78"],
                  ["blue", "#50a5dc"],
                ]
                  .map(
                    ([name, hex]) =>
                      `<button type="button" class="sd-color-dot${sel.tag === name ? " is-active" : ""}" style="background:${hex}" data-act="set-tx-tag" data-tag="${name}" title="${name || "None"}"></button>`
                  )
                  .join("")}
              </div>
              <div class="sd-meta-text">Note</div>
              <textarea class="sd-textarea" data-input="tx-note" placeholder="Add a note for this request...">${esc(sel.note)}</textarea>
            </div>`
          : "";

      return `
        <div class="sd-toolbar">
          <span class="sd-meta-text">${rows.length} of ${sess.transactions.length} requests</span>
          <input type="search" class="sd-input sd-grow" placeholder="Search host, path, body..." value="${esc(state.httpSearch)}" data-input="http-search">
          <select class="sd-select" data-change="http-method" aria-label="Filter by method">
            ${["ALL", "GET", "POST", "OPTIONS"]
              .map((m) => `<option value="${m}"${state.httpMethod === m ? " selected" : ""}>${m === "ALL" ? "All methods" : m}</option>`)
              .join("")}
          </select>
          <button type="button" class="sd-btn${state.httpInScope ? " is-on" : ""}" data-act="toggle-http-scope">In scope</button>
          <button type="button" class="sd-btn${state.httpFindingsOnly ? " is-on" : ""}" data-act="toggle-http-findings">Findings</button>
          <button type="button" class="sd-btn${state.capturing ? " is-run" : ""}" data-act="toggle-capturing">${state.capturing ? "Capturing" : "Paused"}</button>
        </div>
        <div class="sd-table-wrap" tabindex="0" data-keydown="http-table">
          <table class="sd-table">
            <thead>
              <tr>
                <th style="width:46px" class="is-sortable" data-act="sort-http" data-key="id">#${sortArrow("id")}</th>
                <th style="width:155px" class="is-sortable" data-act="sort-http" data-key="host">Host${sortArrow("host")}</th>
                <th style="width:76px" class="is-sortable" data-act="sort-http" data-key="method">Method${sortArrow("method")}</th>
                <th>URL</th>
                <th style="width:78px">Modified</th>
                <th style="width:66px" class="is-sortable" data-act="sort-http" data-key="status">Status${sortArrow("status")}</th>
              </tr>
            </thead>
            <tbody>${tbody}</tbody>
          </table>
        </div>
        <div class="sd-split-pane">
          <div class="sd-split-cols">
            <div class="sd-pane">
              <div class="sd-pane-head">
                <span class="sd-pane-title">Request</span>
                <div class="sd-mode-tabs">
                  ${["pretty", "raw", "hex"]
                    .map((m) => `<button type="button" class="sd-mode-tab${state.reqMode === m ? " is-active" : ""}" data-act="req-mode" data-mode="${m}">${m[0].toUpperCase() + m.slice(1)}</button>`)
                    .join("")}
                </div>
              </div>
              <div class="sd-code-box">${renderCodeLines(reqText, { mode: state.reqMode, isReq: true, search: state.reqSearch })}</div>
              <div class="sd-pane-foot">
                <input type="search" placeholder="Search request" value="${esc(state.reqSearch)}" data-input="req-search">
                <div class="sd-pane-actions">
                  ${sel ? `<button type="button" class="sd-mini-btn" data-act="tx-to-replay">Replay</button><button type="button" class="sd-mini-btn" data-act="tx-to-fuzzer">Fuzzer</button>` : ""}
                  ${jwtInSel ? `<button type="button" class="sd-mini-btn" data-act="tx-to-jwt">JWT ↗</button>` : ""}
                </div>
              </div>
            </div>
            <div class="sd-pane">
              <div class="sd-pane-head">
                <span class="sd-pane-title">Response</span>
                <div class="sd-mode-tabs">
                  ${["pretty", "raw", "hex"]
                    .map((m) => `<button type="button" class="sd-mode-tab${state.resMode === m ? " is-active" : ""}" data-act="res-mode" data-mode="${m}">${m[0].toUpperCase() + m.slice(1)}</button>`)
                    .join("")}
                </div>
              </div>
              <div class="sd-code-box">${renderCodeLines(resText, { mode: state.resMode, isReq: false, search: state.resSearch })}</div>
              <div class="sd-pane-foot">
                <input type="search" placeholder="Search response" value="${esc(state.resSearch)}" data-input="res-search">
                <span class="sd-meta-text">${sel ? `${resText.split("\n").length} lines · ${sel.durationMs} ms` : ""}</span>
              </div>
            </div>
          </div>
          ${notesDrawer}
          <div class="sd-notes-rail">
            <button type="button" class="sd-rail-btn${state.notesOpen ? " is-active" : ""}" data-act="toggle-notes">Notes</button>
          </div>
        </div>`;
    }

    function renderCaptureIntercept() {
      const held = state.interceptQueue.find((q) => q.id === state.selectedInterceptId) || state.interceptQueue[0] || null;
      if (held) state.selectedInterceptId = held.id;
      const queueRows = state.interceptQueue.length
        ? state.interceptQueue
            .map(
              (item) => `<tr class="${held && held.id === item.id ? "is-selected" : ""}" data-act="select-intercept" data-id="${esc(item.id)}">
                <td class="sd-m-post">${esc(item.method)}</td>
                <td>${esc(item.host)}</td>
                <td>${esc(item.path)}</td>
                <td>${esc(item.time)}</td>
              </tr>`
            )
            .join("")
        : `<tr><td colspan="4" style="padding:20px;text-align:center;color:var(--sd-dim)">Queue empty. Click "Queue sample" or "Open browser" to hold a new request.</td></tr>`;

      return `
        <div class="sd-intercept-grid">
          <div class="sd-card">
            <div class="sd-card-head">
              <strong>Intercept (${state.interceptQueue.length})</strong>
              <div style="display:flex;align-items:center;gap:8px">
                <button type="button" class="sd-btn${state.interceptInScope ? " is-on" : ""}" data-act="toggle-intercept-scope">In scope</button>
                <button type="button" class="sd-switch${state.interceptEnabled ? " is-checked" : ""}" data-act="toggle-intercept" aria-label="Toggle Intercept"></button>
              </div>
            </div>
            <div class="sd-table-wrap">
              <table class="sd-table">
                <thead><tr><th style="width:58px">Method</th><th>Host</th><th>Path</th><th style="width:68px">Time</th></tr></thead>
                <tbody>${queueRows}</tbody>
              </table>
            </div>
            <div class="sd-pane-foot" style="justify-content:space-between">
              <span class="sd-meta-text">${state.interceptEnabled ? "Holding matching traffic" : "Intercept off"}</span>
              <button type="button" class="sd-mini-btn" data-act="queue-sample">+ Queue sample</button>
            </div>
          </div>
          <div class="sd-card">
            <div class="sd-card-head">
              <span style="font-family:var(--sd-mono);font-size:11.5px;color:var(--sd-text)">${held ? `${esc(held.method)} https://${esc(held.host)}${esc(held.path)}` : "No held request"}</span>
              <div style="display:flex;gap:6px">
                <button type="button" class="sd-btn is-danger" data-act="intercept-drop"${held ? "" : " disabled"}>Drop</button>
                <button type="button" class="sd-btn is-primary" data-act="intercept-forward"${held ? "" : " disabled"}>Forward</button>
              </div>
            </div>
            <div class="sd-card-body">
              ${
                held
                  ? `<div class="sd-meta-text">Edit headers or JSON body directly (e.g. change <code>"quantity": 1</code> to <code>5</code> or <code>-1</code>), then click <strong>Forward</strong>.</div>
                     <textarea class="sd-textarea" data-input="intercept-raw">${esc(held.raw)}</textarea>`
                  : `<div style="margin:auto;text-align:center;color:var(--sd-dim)">
                       <p style="margin-bottom:10px">All intercepted requests have been handled.</p>
                       <button type="button" class="sd-btn is-primary" data-act="queue-sample">Hold a new POST /v1/cart request</button>
                     </div>`
              }
            </div>
          </div>
        </div>`;
    }

    function renderCaptureReplace() {
      const rows = state.replaceRules
        .map(
          (r) => `<tr>
            <td style="width:52px"><button type="button" class="sd-switch${r.enabled ? " is-checked" : ""}" data-act="toggle-replace" data-id="${esc(r.id)}" aria-label="Toggle rule"></button></td>
            <td><code>${esc(r.scope)}</code></td>
            <td><code>${esc(r.search)}</code></td>
            <td><code>${esc(r.replace)}</code></td>
            <td>${esc(r.note)}</td>
            <td style="width:46px"><button type="button" class="sd-mini-btn" data-act="delete-replace" data-id="${esc(r.id)}">×</button></td>
          </tr>`
        )
        .join("");

      return `
        <div class="sd-toolbar">
          <span class="sd-meta-text">Active Replace rules rewrite simulated traffic automatically when you click "Open browser" (with Intercept off).</span>
        </div>
        <div class="sd-table-wrap">
          <table class="sd-table">
            <thead><tr><th style="width:52px">On</th><th style="width:82px">Scope</th><th>Match</th><th>Replace</th><th>Note</th><th style="width:46px"></th></tr></thead>
            <tbody>${rows}</tbody>
          </table>
        </div>
        <form class="sd-toolbar" data-submit="add-replace" style="border-top:1px solid var(--sd-line);border-bottom:0">
          <input class="sd-input" name="search" placeholder="Match text (e.g. WELCOME10)" required>
          <input class="sd-input" name="replace" placeholder="Replace with (e.g. ADMIN50)" required>
          <input class="sd-input sd-grow" name="note" placeholder="Description">
          <button type="submit" class="sd-btn is-primary">+ Add rule</button>
        </form>`;
    }

    function renderCaptureFindings(sess) {
      const q = state.findingSearch.trim().toLowerCase();
      const filtered = sess.findings.filter((f) => {
        if (state.findingSev !== "ALL" && f.severity !== state.findingSev) return false;
        if (state.findingCat !== "ALL" && f.category !== state.findingCat) return false;
        if (state.findingInScope && !isHostInScope(f.host, sess.scope)) return false;
        if (q && !`${f.title} ${f.host} ${f.path} ${f.category} ${f.evidenceText}`.toLowerCase().includes(q)) return false;
        return true;
      });
      const sel = filtered.find((f) => f.id === state.selectedFindingId) || filtered[0] || null;
      if (sel) state.selectedFindingId = sel.id;
      const tx = sel ? sess.transactions.find((item) => item.id === sel.txId) || sess.transactions[0] : null;
      const reqText = tx ? formatRawHttp(true, tx.req) : "";
      const resText = tx ? formatRawHttp(false, Object.assign({}, tx.res, { body: prettyBody(tx.res.body, tx.res.headers) })) : "";

      const rows = filtered.length
        ? filtered
            .map(
              (f) => `<tr class="${sel && sel.id === f.id ? "is-selected" : ""}" data-act="select-finding" data-id="${esc(f.id)}">
                <td><span class="sd-sev sev-${f.severity.toLowerCase()}">${esc(f.severity)}</span></td>
                <td>${esc(f.category)}</td>
                <td>${esc(f.title)}</td>
                <td>${esc(f.host)}</td>
                <td>${esc(f.path)}</td>
                <td>${esc(f.time)}</td>
              </tr>`
            )
            .join("")
        : `<tr><td colspan="6" style="padding:20px;text-align:center;color:var(--sd-dim)">No findings match the current filter.</td></tr>`;

      return `
        <div class="sd-toolbar">
          <select class="sd-select" data-change="finding-sev">
            ${["ALL", "MEDIUM", "LOW", "INFO"].map((s) => `<option value="${s}"${state.findingSev === s ? " selected" : ""}>${s === "ALL" ? "All severities" : s}</option>`).join("")}
          </select>
          <select class="sd-select" data-change="finding-cat">
            ${["ALL", "nuclei", "disclosure", "cookie", "header", "misconfig"].map((c) => `<option value="${c}"${state.findingCat === c ? " selected" : ""}>${c === "ALL" ? "All categories" : c}</option>`).join("")}
          </select>
          <input type="search" class="sd-input sd-grow" placeholder="Search findings..." value="${esc(state.findingSearch)}" data-input="finding-search">
          <button type="button" class="sd-btn${state.findingInScope ? " is-on" : ""}" data-act="toggle-finding-scope">In scope</button>
          <button type="button" class="sd-btn" data-act="rescan-findings">Rescan</button>
        </div>
        <div class="sd-table-wrap">
          <table class="sd-table">
            <thead>
              <tr>
                <th style="width:82px">Severity</th>
                <th style="width:90px">Category</th>
                <th>Title</th>
                <th style="width:145px">Host</th>
                <th style="width:155px">Path</th>
                <th style="width:70px">Time</th>
              </tr>
            </thead>
            <tbody>${rows}</tbody>
          </table>
        </div>
        ${
          sel
            ? `<div class="sd-evidence-bar">
                 <span class="sd-sev sev-${sel.severity.toLowerCase()}">${esc(sel.severity)}</span>
                 <span class="sd-evidence-pill">${esc(sel.evidenceLabel)}</span>
                 <span style="flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${esc(sel.evidenceText)}</span>
                 <button type="button" class="sd-mini-btn" data-act="finding-to-replay">Replay</button>
                 <button type="button" class="sd-mini-btn" data-act="finding-to-fuzzer">Fuzzer</button>
                 <button type="button" class="sd-mini-btn" data-act="finding-jump">Jump</button>
               </div>`
            : ""
        }
        <div class="sd-split-pane" style="height:220px">
          <div class="sd-split-cols">
            <div class="sd-pane">
              <div class="sd-pane-head"><span class="sd-pane-title">Request</span></div>
              <div class="sd-code-box">${renderCodeLines(reqText, { mode: "pretty", isReq: true })}</div>
            </div>
            <div class="sd-pane">
              <div class="sd-pane-head"><span class="sd-pane-title">Response</span></div>
              <div class="sd-code-box">${renderCodeLines(resText, { mode: "pretty", isReq: false, highlightToken: sel ? sel.highlightToken : "" })}</div>
            </div>
          </div>
        </div>`;
    }

    function renderMap(sess) {
      const originDefs = [
        {
          id: "www.example.com",
          role: "Front",
          x: 230,
          y: 78,
          auth: "Session cookie · session",
          stack: ["Next.js", "Cookie"],
          tech: "Next.js · HTML + OAuth2 client",
          endpoints: [
            { method: "GET", path: "/search?q=trail+runner", txId: 22, auth: "Cookie" },
            { method: "GET", path: "/login", txId: 24, auth: "" },
            { method: "GET", path: "/callback", txId: 30, auth: "Cookie" },
            { method: "GET", path: "/account", txId: 32, auth: "Cookie" },
          ],
        },
        {
          id: "api.example.com",
          role: "API",
          x: 470,
          y: 62,
          auth: "Bearer JWT · Authorization",
          stack: ["Express", "JWT", "nginx/1.25.3"],
          tech: "nginx/1.25.3 · Express JSON API",
          endpoints: [
            { method: "GET", path: "/v1/products/42", txId: 18, auth: "" },
            { method: "GET", path: "/v1/reviews", txId: 20, auth: "" },
            { method: "GET", path: "/v1/me", txId: 34, auth: "JWT" },
            { method: "POST", path: "/v1/cart", txId: 38, auth: "JWT" },
          ],
        },
        {
          id: "auth.example.org",
          role: "Auth",
          x: 470,
          y: 206,
          auth: "OAuth2 + Cookie · auth_sid",
          stack: ["Keycloak", "Cookie"],
          tech: "Keycloak Identity Provider",
          endpoints: [
            { method: "GET", path: "/authorize", txId: 26, auth: "" },
            { method: "POST", path: "/login", txId: 28, auth: "Cookie" },
          ],
        },
        {
          id: "static.example.net",
          role: "Static",
          x: 230,
          y: 256,
          auth: "Public CDN",
          stack: ["Caddy", "Source map"],
          warn: true,
          tech: "Caddy static asset origin (source map exposed)",
          endpoints: [{ method: "GET", path: "/assets/app.js.map", txId: 39, auth: "" }],
        },
      ];

      const visibleOrigins = originDefs.filter((o) => {
        if (state.mapInScope && !isHostInScope(o.id, sess.scope)) return false;
        if (state.mapSearch && !o.id.toLowerCase().includes(state.mapSearch.toLowerCase())) return false;
        return true;
      });
      const selected = visibleOrigins.find((o) => o.id === state.mapSelectedOrigin) || visibleOrigins[0] || originDefs[0];
      state.mapSelectedOrigin = selected.id;

      const filteredEps = selected.endpoints.filter((ep) => {
        if (state.mapEpMethod !== "ALL" && ep.method !== state.mapEpMethod) return false;
        if (state.mapEpSearch && !ep.path.toLowerCase().includes(state.mapEpSearch.toLowerCase())) return false;
        return true;
      });

      const inspectorHtml = `
        <div class="sd-map-inspector">
          <div class="sd-card-head">
            <div>
              <div style="font-weight:650;font-size:13px">${esc(selected.id)}</div>
              <div class="sd-meta-text">https://${esc(selected.id)}</div>
            </div>
            <span class="sd-mod-pill">${isHostInScope(selected.id, sess.scope) ? "In scope" : "Out of scope"}</span>
          </div>
          <div class="sd-subbar" style="height:29px">
            <div class="sd-subtabs">
              <button type="button" class="sd-subtab${state.mapInspectorTab === "apis" ? " is-active" : ""}" style="height:29px" data-act="map-ins-tab" data-tab="apis">APIs</button>
              <button type="button" class="sd-subtab${state.mapInspectorTab === "details" ? " is-active" : ""}" style="height:29px" data-act="map-ins-tab" data-tab="details">Details</button>
            </div>
          </div>
          <div class="sd-map-ins-body">
            ${
              state.mapInspectorTab === "apis"
                ? `<div>
                     <div class="sd-section-h">Authentication</div>
                     <div class="sd-chip">${esc(selected.auth)}</div>
                   </div>
                   <div style="display:flex;gap:6px">
                     <select class="sd-select" style="width:82px" data-change="map-ep-method">
                       ${["ALL", "GET", "POST"].map((m) => `<option value="${m}"${state.mapEpMethod === m ? " selected" : ""}>${m === "ALL" ? "All" : m}</option>`).join("")}
                     </select>
                     <input class="sd-input sd-grow" placeholder="Filter path..." value="${esc(state.mapEpSearch)}" data-input="map-ep-search">
                   </div>
                   <div>
                     <div class="sd-meta-text" style="margin-bottom:6px">${filteredEps.length} of ${selected.endpoints.length} endpoints · click to open</div>
                     ${filteredEps
                       .map(
                         (ep) => `<button type="button" class="sd-ep-row" data-act="jump-tx" data-id="${ep.txId}">
                           <span><strong class="${ep.method === "POST" ? "sd-m-post" : "sd-m-get"}">${esc(ep.method)}</strong> <code>${esc(ep.path)}</code></span>
                           ${ep.auth ? `<span class="sd-tag is-auth">${esc(ep.auth)}</span>` : ""}
                         </button>`
                       )
                       .join("")}
                   </div>`
                : `<div>
                     <div class="sd-section-h">Detected stack</div>
                     <div style="margin-bottom:10px">${selected.stack.map((st) => `<span class="sd-chip">${esc(st)}</span>`).join("")}</div>
                     <div class="sd-section-h">Summary</div>
                     <p style="margin:0;color:var(--sd-soft-text);font-size:11.5px">${esc(selected.tech)}</p>
                   </div>`
            }
          </div>
        </div>`;

      if (state.mapSub === "flow") {
        const flowGroups = [
          {
            title: "PAGE LOAD · www.example.com/products/42",
            steps: [
              { dt: "+0ms", method: "GET", host: "api.example.com", path: "/v1/products/42", status: 200, txId: 18, redirect: false },
              { dt: "+0.2s", method: "GET", host: "api.example.com", path: "/v1/reviews?product_id=42", status: 200, txId: 20, redirect: false },
            ],
          },
          {
            title: "PAGE LOAD · www.example.com/login (OAuth2 handoff)",
            steps: [
              { dt: "+1.1s", method: "GET", host: "www.example.com", path: "/login → auth.example.org/authorize", status: 302, txId: 24, redirect: true },
              { dt: "+1.3s", method: "GET", host: "auth.example.org", path: "/authorize?client_id=shop", status: 200, txId: 26, redirect: false },
              { dt: "+2.4s", method: "POST", host: "auth.example.org", path: "/login → www.example.com/callback", status: 302, txId: 28, redirect: true },
              { dt: "+2.5s", method: "GET", host: "www.example.com", path: "/callback → /account", status: 302, txId: 30, redirect: true },
            ],
          },
          {
            title: "CHECKOUT · api.example.com/v1/cart",
            steps: [
              { dt: "+3.2s", method: "GET", host: "api.example.com", path: "/v1/me", status: 200, txId: 34, redirect: false },
              { dt: "+3.5s", method: "POST", host: "api.example.com", path: "/v1/cart", status: 201, txId: 38, redirect: false },
            ],
          },
        ];

        return `
          <div class="sd-toolbar">
            <button type="button" class="sd-btn" data-act="map-sub" data-sub="origins">Origins</button>
            <button type="button" class="sd-btn is-primary" data-act="map-sub" data-sub="flow">Flow</button>
            <span class="sd-meta-text" style="margin-left:auto">Click any step to open in HTTP history</span>
            <button type="button" class="sd-btn" data-act="copy-mermaid">Copy Mermaid</button>
          </div>
          <div class="sd-map-grid">
            <div class="sd-flow-wrap">
              <div class="sd-flow-lanes">
                <div class="sd-flow-lane-head"><strong>Client</strong><div class="sd-meta-text">Browser</div></div>
                <div class="sd-flow-lane-head is-focus"><strong>www.example.com</strong><div class="sd-meta-text">Front</div></div>
                <div class="sd-flow-lane-head"><strong>api.example.com</strong><div class="sd-meta-text">API</div></div>
                <div class="sd-flow-lane-head"><strong>auth.example.org</strong><div class="sd-meta-text">Auth</div></div>
              </div>
              ${flowGroups
                .map(
                  (g) => `<div class="sd-flow-group">
                    <div class="sd-flow-group-title">${esc(g.title)}</div>
                    ${g.steps
                      .map(
                        (s) => `<button type="button" class="sd-flow-step" data-act="jump-tx" data-id="${s.txId}">
                          <span class="sd-meta-text">${esc(s.dt)}</span>
                          <span class="sd-flow-arrow">
                            <span class="${s.method === "POST" ? "sd-m-post" : "sd-m-get"}">${esc(s.method)}</span>
                            <span>${esc(s.path)}</span>
                            <span class="sd-flow-line${s.redirect ? " is-redirect" : ""}"></span>
                          </span>
                          <span class="${s.status >= 300 ? "sd-st-3xx" : "sd-st-2xx"}">${s.status}</span>
                        </button>`
                      )
                      .join("")}
                  </div>`
                )
                .join("")}
            </div>
            ${inspectorHtml}
          </div>`;
      }

      // Origins graph view
      const hasOrigin = (id) => visibleOrigins.some((o) => o.id === id);
      const edges = [];
      if (hasOrigin("www.example.com")) {
        edges.push({ d: "M 186 116 C 206 116, 210 116, 230 116", color: "#5f7a90", dash: "4 3" });
      }
      if (state.mapLinks.api && hasOrigin("www.example.com") && hasOrigin("api.example.com")) {
        edges.push({ d: "M 404 112 C 435 112, 440 100, 470 100", color: "#c9a96e", dash: "5 4" });
      }
      if (state.mapLinks.nav && hasOrigin("www.example.com") && hasOrigin("auth.example.org")) {
        edges.push({ d: "M 404 130 C 436 142, 434 228, 470 236", color: "#d8b86f", dash: "5 4" });
      }
      if (state.mapLinks.scripts && hasOrigin("www.example.com") && hasOrigin("static.example.net")) {
        edges.push({ d: "M 317 166 C 317 205, 317 215, 317 256", color: "#7ba6c2", dash: "3 3" });
      }

      return `
        <div class="sd-toolbar">
          <button type="button" class="sd-btn is-primary" data-act="map-sub" data-sub="origins">Origins</button>
          <button type="button" class="sd-btn" data-act="map-sub" data-sub="flow">Flow</button>
          <button type="button" class="sd-btn" data-act="map-zoom" data-delta="-0.1">−</button>
          <span class="sd-meta-text">${Math.round(state.mapZoom * 100)}%</span>
          <button type="button" class="sd-btn" data-act="map-zoom" data-delta="0.1">+</button>
          <input type="search" class="sd-input sd-grow" placeholder="Find an origin" value="${esc(state.mapSearch)}" data-input="map-search">
          <button type="button" class="sd-btn${state.mapInScope ? " is-on" : ""}" data-act="toggle-map-scope">In scope</button>
        </div>
        <div class="sd-map-grid">
          <div class="sd-map-canvas-wrap">
            <div class="sd-map-stage">
              <div class="sd-map-world" style="transform:scale(${state.mapZoom})">
                <svg class="sd-map-svg" viewBox="0 0 680 410">
                  ${edges
                    .map(
                      (e) =>
                        `<path d="${e.d}" fill="none" stroke="${e.color}" stroke-width="1.7" stroke-dasharray="${e.dash}" stroke-linecap="round"/>`
                    )
                    .join("")}
                </svg>
                <div class="sd-map-node is-client" style="left:38px;top:82px;cursor:default">
                  <div class="sd-node-title">Chrome</div>
                  <div class="sd-node-sub">Browser · 127.0.0.1 · 22 rows</div>
                </div>
                <div class="sd-map-node is-client" style="left:38px;top:172px;cursor:default">
                  <div class="sd-node-title">curl</div>
                  <div class="sd-node-sub">Tool · 127.0.0.1 · 5 rows</div>
                </div>
                ${visibleOrigins
                  .map(
                    (o) => `<button type="button" class="sd-map-node${o.id === selected.id ? " is-selected" : ""}" style="left:${o.x}px;top:${o.y}px" data-act="select-origin" data-id="${esc(o.id)}">
                      <div class="sd-node-title">${esc(o.id)}</div>
                      <div class="sd-node-tags">
                        <span class="sd-tag">${esc(o.role)}</span>
                        ${o.stack
                          .slice(0, 2)
                          .map((st) => `<span class="sd-tag ${st === "Source map" ? "is-warn" : st === "Cookie" || st === "JWT" ? "is-auth" : ""}">${esc(st)}</span>`)
                          .join("")}
                      </div>
                      <div class="sd-node-sub">${o.endpoints.length} API paths · click to inspect</div>
                    </button>`
                  )
                  .join("")}
              </div>
            </div>
            <div class="sd-map-legend">
              <span>Links by request:</span>
              <div style="display:flex;gap:6px;flex-wrap:wrap">
                <button type="button" class="sd-mini-btn${state.mapLinks.api ? " is-on" : ""}" style="${state.mapLinks.api ? "border-color:var(--sd-toggle-on);color:var(--sd-toggle-on)" : ""}" data-act="toggle-map-link" data-link="api">API calls</button>
                <button type="button" class="sd-mini-btn" style="${state.mapLinks.nav ? "border-color:var(--sd-point);color:var(--sd-point)" : ""}" data-act="toggle-map-link" data-link="nav">Page navigations</button>
                <button type="button" class="sd-mini-btn" style="${state.mapLinks.scripts ? "border-color:#7ba6c2;color:#7ba6c2" : ""}" data-act="toggle-map-link" data-link="scripts">Scripts</button>
              </div>
            </div>
          </div>
          ${inspectorHtml}
        </div>`;
    }

    function renderScan(sess) {
      const sel = state.scanResults.find((r) => r.id === state.selectedScanId) || state.scanResults[0] || null;
      const tx = sel ? sess.transactions.find((x) => x.id === sel.txId) || sess.transactions[0] : null;
      const reqText = tx ? formatRawHttp(true, tx.req) : "";
      const resText = tx ? formatRawHttp(false, Object.assign({}, tx.res, { body: prettyBody(tx.res.body, tx.res.headers) })) : "";

      return `
        <div class="sd-scan-grid">
          <div class="sd-card">
            <div class="sd-card-head"><strong>Manual scan</strong><span class="sd-meta-text">Active Scan</span></div>
            <div class="sd-card-body">
              <div class="sd-meta-text">Targets</div>
              <textarea class="sd-textarea" style="min-height:66px;flex:0 0 66px" data-input="scan-targets">${esc(state.scanTargets)}</textarea>
              <button type="button" class="sd-btn is-primary" style="justify-content:center;height:30px" data-act="start-scan"${state.scanRunning ? " disabled" : ""}>${state.scanRunning ? `Scanning (${state.scanSent}/${state.scanTotal})...` : "Start scan"}</button>
              <div style="border:1px solid var(--sd-line);border-radius:6px;padding:9px;background:var(--sd-shell)">
                <div style="display:flex;justify-content:space-between;align-items:center">
                  <strong>${esc(state.scanTargets.trim() || "https://admin.example.com")}</strong>
                  <span class="sd-tag">${state.scanRunning ? "running" : "completed"}</span>
                </div>
                <div class="sd-meta-text" style="margin-top:4px">${state.scanSent} of ${state.scanTotal} sent · ${state.scanResults.length} matched</div>
              </div>
              <div style="border-top:1px solid var(--sd-line);padding-top:10px;display:flex;flex-direction:column;gap:8px">
                <div style="display:flex;justify-content:space-between"><strong>Template library</strong><span class="sd-tag">v10.5.2 verified</span></div>
                <div class="sd-meta-text">14,224 templates · 2,088 passive · 9,914 scan</div>
                <div style="display:flex;justify-content:space-between;align-items:center">
                  <span>Update daily</span>
                  <button type="button" class="sd-switch${state.scanUpdateDaily ? " is-checked" : ""}" data-act="toggle-scan-daily" aria-label="Update daily"></button>
                </div>
                <div style="display:flex;justify-content:space-between;align-items:center">
                  <span>Auto scan</span>
                  <button type="button" class="sd-switch${state.scanAutoScan ? " is-checked" : ""}" data-act="toggle-scan-auto" aria-label="Auto scan"></button>
                </div>
              </div>
            </div>
          </div>
          <div class="sd-card">
            <div class="sd-card-head">
              <strong>Results (${state.scanResults.length})</strong>
              <button type="button" class="sd-btn${state.scanMatchedOnly ? " is-primary" : ""}" data-act="toggle-scan-matched">Matched only</button>
            </div>
            <div class="sd-table-wrap">
              <table class="sd-table">
                <thead><tr><th style="width:62px">Status</th><th style="width:66px">Method</th><th>Request</th><th>Template</th><th style="width:64px">Time</th></tr></thead>
                <tbody>
                  ${
                    state.scanResults.length
                      ? state.scanResults
                          .map(
                            (r) => `<tr class="${sel && sel.id === r.id ? "is-selected" : ""}" data-act="select-scan" data-id="${esc(r.id)}">
                              <td class="sd-st-2xx">${r.status}</td>
                              <td class="sd-m-get">${esc(r.method)}</td>
                              <td>${esc(r.path)}</td>
                              <td style="color:var(--sd-point)">${esc(r.template)}</td>
                              <td>${r.timeMs} ms</td>
                            </tr>`
                          )
                          .join("")
                      : `<tr><td colspan="5" style="padding:20px;text-align:center;color:var(--sd-dim)">${state.scanRunning ? "Sending template probes..." : "Click Start scan to run Nuclei templates."}</td></tr>`
                  }
                </tbody>
              </table>
            </div>
          </div>
          <div class="sd-card">
            <div class="sd-card-head">
              <strong>${sel ? `${esc(sel.method)} ${esc(sel.path)}` : "Details"}</strong>
              ${tx ? `<button type="button" class="sd-mini-btn" data-act="jump-tx" data-id="${tx.id}">Open in HTTP</button>` : ""}
            </div>
            <div class="sd-card-body" style="padding:0;gap:0">
              <div class="sd-pane-head"><span class="sd-pane-title">Request</span></div>
              <div class="sd-code-box" style="flex:0 0 130px">${renderCodeLines(reqText, { mode: "pretty", isReq: true })}</div>
              <div class="sd-pane-head" style="border-top:1px solid var(--sd-line)"><span class="sd-pane-title">Response</span></div>
              <div class="sd-code-box">${renderCodeLines(resText, { mode: "pretty", isReq: false })}</div>
            </div>
          </div>
        </div>`;
    }

    function newReplayTab() {
      return {
        id: "rt-" + Date.now(),
        name: `Tab ${state.replayTabs.length + 1}`,
        pinned: false,
        scheme: "HTTPS",
        host: "api.example.com",
        port: 443,
        version: "HTTP/1.1",
        rawReq: `GET /v1/me HTTP/1.1\nhost: api.example.com\nauthorization: Bearer ${SAMPLE_JWT}`,
        history: [],
        historyIdx: -1,
      };
    }

    function renderReplay() {
      const tab = state.replayTabs.find((x) => x.id === state.activeReplayTabId) || state.replayTabs[0];
      state.activeReplayTabId = tab.id;
      const cur = tab.history[tab.historyIdx] || null;
      const resText = cur
        ? formatRawHttp(false, Object.assign({}, cur.res, { body: state.replayResMode === "pretty" ? prettyBody(cur.res.body, cur.res.headers) : cur.res.body }))
        : "";

      const reqMode = state.replayReqMode;
      const reqLines = tab.rawReq.split("\n").length;
      // Pretty and Raw stay editable, as in the app: the textarea sits over the
      // highlighted lines with its own text transparent, so the caret and the
      // selection are the browser's and the colours are the demo's.
      const reqBody =
        reqMode === "hex"
          ? `<div class="sd-code-box">${renderCodeLines(tab.rawReq, { mode: "hex", search: state.replayReqSearch })}</div>`
          : `<div class="sd-editor">
              <div class="sd-editor-inner">
                <div class="sd-editor-hl" data-hl="replay-req" aria-hidden="true">${renderCodeLines(tab.rawReq, { mode: reqMode, isReq: true, search: state.replayReqSearch })}</div>
                <textarea class="sd-editor-input" spellcheck="false" data-input="replay-req" aria-label="Request">${esc(tab.rawReq)}</textarea>
              </div>
            </div>`;

      return `
        <div class="sd-replay-tabs">
          <div class="sd-replay-tab-list">
            ${state.replayTabs
              .map(
                (rt) => `<div class="sd-replay-tab${rt.id === tab.id ? " is-active" : ""}${rt.pinned ? " is-pinned" : ""}">
                  <button type="button" class="sd-replay-tab-name" data-act="select-replay-tab" data-id="${esc(rt.id)}">${rt.pinned ? '<span class="sd-replay-tab-pin" aria-hidden="true">\uD83D\uDCCC</span>' : ""}${esc(rt.name)}</button>
                  <button type="button" class="sd-replay-tab-close" data-act="close-replay-tab" data-id="${esc(rt.id)}" aria-label="Close ${esc(rt.name)}">×</button>
                </div>`
              )
              .join("")}
          </div>
          <button type="button" class="sd-icon-btn" data-act="new-replay-tab" title="New Replay tab" aria-label="New Replay tab">+</button>
        </div>
        <div class="sd-toolbar">
          <button type="button" class="sd-btn is-primary" data-act="replay-send" title="Edit quantity or coupon (VIP25 / ADMIN50), then Send">Send</button>
          <button type="button" class="sd-btn" disabled>Cancel</button>
          <button type="button" class="sd-btn" data-act="replay-prev"${tab.historyIdx <= 0 ? " disabled" : ""} title="Previous response">&lt;</button>
          <button type="button" class="sd-btn" data-act="replay-next"${tab.historyIdx >= tab.history.length - 1 ? " disabled" : ""} title="Next response">&gt;</button>
          <span style="flex:1"></span>
          <select class="sd-select" data-change="replay-scheme">
            <option value="HTTPS"${tab.scheme === "HTTPS" ? " selected" : ""}>HTTPS</option>
            <option value="HTTP"${tab.scheme === "HTTP" ? " selected" : ""}>HTTP</option>
          </select>
          <input class="sd-input sd-replay-host" value="${esc(tab.host)}" data-input="replay-host" aria-label="Target host">
          <input class="sd-input" style="width:58px;text-align:center" value="${esc(tab.port)}" data-input="replay-port" aria-label="Target port">
          <select class="sd-select" data-change="replay-version">
            <option value="HTTP/1.1"${tab.version === "HTTP/1.1" ? " selected" : ""}>HTTP/1.1</option>
            <option value="HTTP/2"${tab.version === "HTTP/2" ? " selected" : ""}>HTTP/2</option>
          </select>
        </div>
        <div class="sd-replay-split">
          <div class="sd-pane">
            <div class="sd-pane-head">
              <span class="sd-pane-title">Request</span>
              <div class="sd-mode-tabs">
                ${["pretty", "raw", "hex"]
                  .map((m) => `<button type="button" class="sd-mode-tab${reqMode === m ? " is-active" : ""}" data-act="replay-req-mode" data-mode="${m}">${m[0].toUpperCase() + m.slice(1)}</button>`)
                  .join("")}
              </div>
            </div>
            ${reqBody}
            <div class="sd-pane-foot">
              <input type="search" placeholder="Search request" value="${esc(state.replayReqSearch)}" data-input="replay-req-search">
              <span class="sd-meta-text" data-meta="replay-req-lines">${reqLines} lines</span>
            </div>
          </div>
          <div class="sd-pane">
            <div class="sd-pane-head">
              <span class="sd-pane-title">Response</span>
              <div class="sd-mode-tabs">
                ${["pretty", "raw", "hex"]
                  .map((m) => `<button type="button" class="sd-mode-tab${state.replayResMode === m ? " is-active" : ""}" data-act="replay-res-mode" data-mode="${m}">${m[0].toUpperCase() + m.slice(1)}</button>`)
                  .join("")}
              </div>
            </div>
            <div class="sd-code-box">${renderCodeLines(resText, { mode: state.replayResMode, isReq: false, search: state.replayResSearch })}</div>
            <div class="sd-pane-foot">
              <input type="search" placeholder="Search response" value="${esc(state.replayResSearch)}" data-input="replay-res-search">
              <span class="sd-meta-text">${cur ? `${resText.split("\n").length} lines · ${cur.durationMs} ms` : "Not sent yet"}</span>
            </div>
          </div>
        </div>`;
    }

    function renderFuzzer() {
      const positions = (state.fuzzRawReq.match(/§[^§]*§/g) || []).length;
      const payloadsCount = state.fuzzPayloads.split("\n").filter((l) => l.trim().length > 0).length;
      const sorted = getSortedFuzzResults();
      const sel = sorted.find((r) => r.idx === state.selectedFuzzIdx) || sorted[0] || null;
      const arrow = (k) => (state.fuzzSortKey === k ? (state.fuzzSortDir === "asc" ? " ↑" : " ↓") : "");

      return `
        <div class="sd-fuzzer-top">
          <div class="sd-card">
            <div class="sd-card-head">
              <span><strong>Request</strong> <span class="sd-meta-text">${positions} position${positions === 1 ? "" : "s"}</span></span>
              <div style="display:flex;gap:5px">
                <button type="button" class="sd-mini-btn" data-act="fuzz-add-marker">Add §</button>
                <button type="button" class="sd-mini-btn" data-act="fuzz-clear-markers">Clear §</button>
              </div>
            </div>
            <textarea class="sd-textarea" style="border:0;border-radius:0;flex:1" data-input="fuzz-req">${esc(state.fuzzRawReq)}</textarea>
          </div>
          <div class="sd-card">
            <div class="sd-card-head">
              <span><strong>Payloads</strong> <span class="sd-meta-text">${payloadsCount} payloads</span></span>
              <span class="sd-meta-text">One per line</span>
            </div>
            <textarea class="sd-textarea" style="border:0;border-radius:0;flex:1" data-input="fuzz-payloads">${esc(state.fuzzPayloads)}</textarea>
          </div>
        </div>
        <div class="sd-toolbar" style="margin-top:10px;border-top:1px solid var(--sd-line)">
          <strong>Run</strong>
          <span class="sd-meta-text">Sniper · one at a time · ${payloadsCount} payloads → ${payloadsCount * Math.max(1, positions)} planned requests</span>
          <div style="margin-left:auto;display:flex;gap:6px">
            <button type="button" class="sd-btn" data-act="fuzz-reset">Reset</button>
            <button type="button" class="sd-btn is-primary" data-act="fuzz-start"${state.fuzzRunning ? " disabled" : ""}>${state.fuzzRunning ? "Running..." : "Start"}</button>
          </div>
        </div>
        <div class="sd-table-wrap">
          <table class="sd-table">
            <thead>
              <tr>
                <th style="width:46px" class="is-sortable" data-act="sort-fuzz" data-key="idx">#${arrow("idx")}</th>
                <th>Payload</th>
                <th style="width:92px" class="is-sortable" data-act="sort-fuzz" data-key="status">Status${arrow("status")}</th>
                <th style="width:98px" class="is-sortable" data-act="sort-fuzz" data-key="durationMs">Duration${arrow("durationMs")}</th>
                <th style="width:98px" class="is-sortable" data-act="sort-fuzz" data-key="bytes">Response${arrow("bytes")}</th>
                <th style="width:105px">Transaction</th>
              </tr>
            </thead>
            <tbody>
              ${sorted
                .map((r) => {
                  const sCls = r.status >= 500 ? "sd-st-5xx" : r.status >= 400 ? "sd-st-4xx" : "sd-st-2xx";
                  return `<tr class="${sel && sel.idx === r.idx ? "is-selected" : ""}" data-act="select-fuzz" data-idx="${r.idx}">
                    <td>${r.idx}</td>
                    <td><code>${esc(r.payload)}</code></td>
                    <td class="${sCls}">${r.status}</td>
                    <td>${r.durationMs} ms</td>
                    <td>${r.bytes} B</td>
                    <td><code>${esc(r.txHash)}</code></td>
                  </tr>`;
                })
                .join("")}
            </tbody>
          </table>
        </div>
        ${
          sel
            ? `<div class="sd-evidence-bar" style="justify-content:space-between">
                 <span><strong>Payload:</strong> <code>${esc(sel.payload)}</code> · <strong class="${sel.status >= 500 ? "sd-st-5xx" : sel.status >= 400 ? "sd-st-4xx" : "sd-st-2xx"}">HTTP ${sel.status}</strong></span>
                 <code style="color:var(--sd-soft-text);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;max-width:62%">${esc(sel.body)}</code>
               </div>`
            : ""
        }`;
    }

    function renderTools() {
      const subTabs = [
        ["jwt", "JWT"],
        ["encode", "Encode"],
        ["hash", "Hash"],
        ["json", "JSON"],
      ];
      let inputTitle = "INPUT";
      let inputAttr = "";
      let inputVal = "";
      let outputTitle = "";
      let outputBody = "";

      if (state.toolsSub === "jwt") {
        inputAttr = "tools-jwt";
        inputVal = state.toolsJwtInput;
        outputTitle = "JWT output";
        const parsed = parseJwt(state.toolsJwtInput);
        if (parsed) {
          const decodedText = `${JSON.stringify(parsed.header, null, 2)}.${JSON.stringify(parsed.payload, null, 2)}.${parsed.sig}`;
          outputBody = `
            <div class="sd-kv-row"><div class="sd-kv-label"><span>Decode</span><button type="button" class="sd-mini-btn" data-act="copy-text" data-val="${esc(decodedText)}">Copy</button></div><div class="sd-kv-val">${esc(decodedText)}</div></div>
            <div class="sd-kv-row"><div class="sd-kv-label"><span>none Payload</span><button type="button" class="sd-mini-btn" data-act="copy-text" data-val="${esc(parsed.none)}">Copy</button></div><div class="sd-kv-val">${esc(parsed.none)}</div></div>
            <div class="sd-kv-row"><div class="sd-kv-label"><span>NonE Payload</span><button type="button" class="sd-mini-btn" data-act="copy-text" data-val="${esc(parsed.NonE)}">Copy</button></div><div class="sd-kv-val">${esc(parsed.NonE)}</div></div>
            <div class="sd-kv-row"><div class="sd-kv-label"><span>NONE Payload</span><button type="button" class="sd-mini-btn" data-act="copy-text" data-val="${esc(parsed.NONE)}">Copy</button></div><div class="sd-kv-val">${esc(parsed.NONE)}</div></div>`;
        } else {
          outputBody = `<div class="sd-meta-text">Paste a valid JWT (header.payload.signature) to decode claims and generate <code>alg: none</code> variants.</div>`;
        }
      } else if (state.toolsSub === "encode") {
        inputAttr = "tools-encode";
        inputVal = state.toolsEncodeInput;
        outputTitle = "Encode / Decode output";
        const v = state.toolsEncodeInput || "";
        const b64 = (() => {
          try {
            const bytes = new TextEncoder().encode(v);
            let bin = "";
            bytes.forEach((b) => (bin += String.fromCharCode(b)));
            return btoa(bin);
          } catch (_) {
            return "(error)";
          }
        })();
        const b64Dec = (() => {
          try {
            const bin = atob(v.trim());
            return new TextDecoder().decode(Uint8Array.from(bin, (c) => c.charCodeAt(0)));
          } catch (_) {
            return "(not valid Base64)";
          }
        })();
        const urlEnc = encodeURIComponent(v);
        const urlDec = (() => {
          try {
            return decodeURIComponent(v);
          } catch (_) {
            return "(invalid % encoding)";
          }
        })();
        const hex = Array.from(new TextEncoder().encode(v), (b) => b.toString(16).padStart(2, "0")).join("");
        const rows = [
          ["Base64 encode", b64],
          ["Base64 decode", b64Dec],
          ["URL encode", urlEnc],
          ["URL decode", urlDec],
          ["Hex", hex],
        ];
        outputBody = rows
          .map(
            ([label, val]) =>
              `<div class="sd-kv-row"><div class="sd-kv-label"><span>${esc(label)}</span><button type="button" class="sd-mini-btn" data-act="copy-text" data-val="${esc(val)}">Copy</button></div><div class="sd-kv-val">${esc(val)}</div></div>`
          )
          .join("");
      } else if (state.toolsSub === "hash") {
        inputAttr = "tools-hash";
        inputVal = state.toolsHashInput;
        outputTitle = "Hash digests (Web Crypto)";
        if (!state.toolsHashes) {
          outputBody = `<div class="sd-meta-text">Computing SHA digests...</div>`;
          computeHashes(state.toolsHashInput).then((res) => {
            state.toolsHashes = res;
            if (state.topTab === "tools" && state.toolsSub === "hash") render();
          });
        } else {
          outputBody = Object.entries(state.toolsHashes)
            .map(
              ([alg, digest]) =>
                `<div class="sd-kv-row"><div class="sd-kv-label"><span>${esc(alg)}</span><button type="button" class="sd-mini-btn" data-act="copy-text" data-val="${esc(digest)}">Copy</button></div><div class="sd-kv-val">${esc(digest)}</div></div>`
            )
            .join("");
        }
      } else {
        inputAttr = "tools-json";
        inputVal = state.toolsJsonInput;
        outputTitle = "JSON formatter";
        try {
          const parsed = JSON.parse(state.toolsJsonInput);
          const pretty = JSON.stringify(parsed, null, 2);
          const mini = JSON.stringify(parsed);
          outputBody = `
            <div class="sd-kv-row"><div class="sd-kv-label"><span>Pretty</span><button type="button" class="sd-mini-btn" data-act="copy-text" data-val="${esc(pretty)}">Copy</button></div><div class="sd-kv-val">${esc(pretty)}</div></div>
            <div class="sd-kv-row"><div class="sd-kv-label"><span>Minified</span><button type="button" class="sd-mini-btn" data-act="copy-text" data-val="${esc(mini)}">Copy</button></div><div class="sd-kv-val">${esc(mini)}</div></div>`;
        } catch (err) {
          outputBody = `<div style="color:#e89aa2;font-family:var(--sd-mono)">Invalid JSON: ${esc(err.message)}</div>`;
        }
      }

      return `
        <div class="sd-tools-grid">
          <div class="sd-card">
            <div class="sd-card-head"><strong>Tools</strong><span class="sd-meta-text">Runs locally in browser</span></div>
            <div class="sd-card-body">
              <div class="sd-tool-pills">
                ${subTabs
                  .map(
                    ([id, label]) =>
                      `<button type="button" class="sd-tool-pill${state.toolsSub === id ? " is-active" : ""}" data-act="tools-sub" data-sub="${id}">${label}</button>`
                  )
                  .join("")}
              </div>
              <div class="sd-meta-text" style="margin-top:4px">${inputTitle}</div>
              <textarea class="sd-textarea" data-input="${inputAttr}">${esc(inputVal)}</textarea>
            </div>
          </div>
          <div class="sd-card">
            <div class="sd-card-head"><strong>${esc(outputTitle)}</strong></div>
            <div class="sd-card-body">${outputBody}</div>
          </div>
        </div>`;
    }

    function renderScope(sess) {
      const matched = isHostInScope(state.scopeTestHost, sess.scope);
      return `
        <div class="sd-overview-wrap">
          <div style="display:flex;justify-content:space-between;align-items:baseline;flex-wrap:wrap;gap:8px">
            <div>
              <h3 style="margin:0;font-size:15px;color:var(--sd-text)">Scope · ${esc(sess.name)}</h3>
              <div class="sd-meta-text">Shared by HTTP history, Intercept, Findings, and Service Map. Exclude always overrides Include.</div>
            </div>
          </div>
          <div class="sd-overview-cols" style="grid-template-columns:1fr 1fr">
            <div class="sd-card">
              <div class="sd-card-head"><strong>Include patterns</strong><span class="sd-meta-text">Empty = all hosts</span></div>
              <div class="sd-card-body">
                <div>
                  ${sess.scope.include
                    .map(
                      (p) =>
                        `<span class="sd-chip">${esc(p)}<button type="button" data-act="rm-scope" data-kind="include" data-val="${esc(p)}" aria-label="Remove">×</button></span>`
                    )
                    .join("") || '<span class="sd-meta-text">(All hosts admitted)</span>'}
                </div>
                <form style="display:flex;gap:6px;margin-top:auto" data-submit="add-scope" data-kind="include">
                  <input class="sd-input sd-grow" name="pattern" placeholder="e.g. *.example.org" required>
                  <button type="submit" class="sd-btn is-primary">Add</button>
                </form>
              </div>
            </div>
            <div class="sd-card">
              <div class="sd-card-head"><strong>Exclude patterns</strong><span class="sd-meta-text">Always wins</span></div>
              <div class="sd-card-body">
                <div>
                  ${sess.scope.exclude
                    .map(
                      (p) =>
                        `<span class="sd-chip">${esc(p)}<button type="button" data-act="rm-scope" data-kind="exclude" data-val="${esc(p)}" aria-label="Remove">×</button></span>`
                    )
                    .join("") || '<span class="sd-meta-text">(None)</span>'}
                </div>
                <form style="display:flex;gap:6px;margin-top:auto" data-submit="add-scope" data-kind="exclude">
                  <input class="sd-input sd-grow" name="pattern" placeholder="e.g. static.example.net" required>
                  <button type="submit" class="sd-btn is-danger">Exclude</button>
                </form>
              </div>
            </div>
          </div>
          <div class="sd-card">
            <div class="sd-card-head"><strong>Live matcher check</strong></div>
            <div class="sd-card-body" style="flex-direction:row;align-items:center;flex-wrap:wrap">
              <input class="sd-input sd-grow" value="${esc(state.scopeTestHost)}" data-input="scope-test" placeholder="Type a hostname or URL (e.g. static.example.net)">
              <span class="sd-sev ${matched ? "sev-low" : "sev-high"}">${matched ? "IN SCOPE" : "EXCLUDED / OUT OF SCOPE"}</span>
            </div>
          </div>
        </div>`;
    }

    function renderSessionOverview(sess) {
      const hostCounts = {};
      for (const tx of sess.transactions) {
        hostCounts[tx.host] = (hostCounts[tx.host] || 0) + 1;
      }
      const topHosts = Object.entries(hostCounts).sort((a, b) => b[1] - a[1]);
      const sevCounts = { MEDIUM: 0, LOW: 0, INFO: 0 };
      for (const f of sess.findings) {
        sevCounts[f.severity] = (sevCounts[f.severity] || 0) + 1;
      }

      return `
        <div class="sd-overview-wrap">
          <div>
            <div style="font-size:16px;font-weight:600;color:var(--sd-text)">${esc(sess.name)}</div>
            <div class="sd-meta-text" style="font-family:var(--sd-mono)">~/.sniper/sessions/${esc(sess.id)}</div>
          </div>
          <div class="sd-kpi-grid">
            <div class="sd-kpi"><div class="sd-kpi-val">${sess.transactions.length}</div><div class="sd-kpi-sub">Requests</div></div>
            <div class="sd-kpi"><div class="sd-kpi-val">${sess.findings.length}</div><div class="sd-kpi-sub">${sevCounts.MEDIUM} medium · ${sevCounts.LOW} low · ${sevCounts.INFO} info</div></div>
            <div class="sd-kpi"><div class="sd-kpi-val" style="font-size:14px;padding-top:4px">${esc(sess.lastCapture)}</div><div class="sd-kpi-sub">Last HTTP capture</div></div>
            <div class="sd-kpi"><div class="sd-kpi-val">${esc(sess.diskSize)}</div><div class="sd-kpi-sub">On disk</div></div>
          </div>
          <div class="sd-overview-cols">
            <div>
              <div class="sd-section-h">Scope</div>
              ${sess.scope.include.map((p) => `<span class="sd-chip">${esc(p)}</span>`).join("") || '<span class="sd-meta-text">All hosts</span>'}
              <div style="margin-top:8px"><button type="button" class="sd-mini-btn" data-act="top-tab" data-tab="scope">Edit scope →</button></div>
            </div>
            <div>
              <div class="sd-section-h">Hosts</div>
              ${topHosts
                .map(
                  ([host, cnt]) =>
                    `<div style="display:flex;justify-content:space-between;padding:2px 0;font-size:12px"><span>${esc(host)}</span><span class="sd-meta-text">${cnt}</span></div>`
                )
                .join("")}
            </div>
            <div>
              <div class="sd-section-h">Marked and kept</div>
              <div style="display:flex;flex-direction:column;gap:5px;font-size:12px;color:var(--sd-soft-text)">
                <div>${sess.transactions.filter((x) => x.tag).length} marked in HTTP history</div>
                <button type="button" class="sd-mini-btn" style="align-self:flex-start" data-act="top-tab" data-tab="replay">Pinned in Replay: Cart total check →</button>
                <button type="button" class="sd-mini-btn" style="align-self:flex-start" data-act="top-tab" data-tab="scan">Manual scan: 3 matched →</button>
              </div>
            </div>
          </div>
          <div>
            <div class="sd-section-h">Findings</div>
            <div style="display:flex;gap:12px;align-items:center">
              <span class="sd-sev sev-medium">MEDIUM</span><span>${sevCounts.MEDIUM}</span>
              <span class="sd-sev sev-low">LOW</span><span>${sevCounts.LOW}</span>
              <span class="sd-sev sev-info">INFO</span><span>${sevCounts.INFO}</span>
              <button type="button" class="sd-mini-btn" style="margin-left:8px" data-act="open-preset" data-preset="findings">Review findings →</button>
            </div>
          </div>
        </div>`;
    }

    function renderMainContent(sess) {
      if (state.topTab === "capture") {
        const subHtml = `
          <div class="sd-subbar">
            <div class="sd-subtabs">
              <button type="button" class="sd-subtab${state.captureSub === "intercept" ? " is-active" : ""}" data-act="capture-sub" data-sub="intercept">Intercept${state.interceptQueue.length ? ` <span class="sd-badge-count is-gold">${state.interceptQueue.length}</span>` : ""}</button>
              <button type="button" class="sd-subtab${state.captureSub === "http" ? " is-active" : ""}" data-act="capture-sub" data-sub="http">HTTP</button>
              <button type="button" class="sd-subtab${state.captureSub === "replace" ? " is-active" : ""}" data-act="capture-sub" data-sub="replace">Replace</button>
              <button type="button" class="sd-subtab${state.captureSub === "findings" ? " is-active" : ""}" data-act="capture-sub" data-sub="findings">Findings <span class="sd-badge-count">${sess.findings.length}</span></button>
            </div>
          </div>`;
        const view =
          state.captureSub === "intercept"
            ? renderCaptureIntercept()
            : state.captureSub === "replace"
            ? renderCaptureReplace()
            : state.captureSub === "findings"
            ? renderCaptureFindings(sess)
            : renderCaptureHttp(sess);
        return `${subHtml}<div class="sd-view">${view}</div>`;
      }
      if (state.topTab === "map") return `<div class="sd-view">${renderMap(sess)}</div>`;
      if (state.topTab === "scan") return `<div class="sd-view">${renderScan(sess)}</div>`;
      if (state.topTab === "replay") return `<div class="sd-view">${renderReplay()}</div>`;
      if (state.topTab === "fuzzer") return `<div class="sd-view">${renderFuzzer()}</div>`;
      if (state.topTab === "tools") return `<div class="sd-view">${renderTools()}</div>`;
      if (state.topTab === "scope") return `<div class="sd-view">${renderScope(sess)}</div>`;
      // The app has these tabs; the demo shows them so its bar reads the same,
      // and says plainly that it does not simulate them.
      if (state.topTab === "sequence" || state.topTab === "logger") {
        const name = state.topTab === "sequence" ? "Sequence" : "Logger";
        return `<div class="sd-view"><div class="sd-empty-state"><strong>${name}</strong><span>${esc(t.notSimulated)}</span></div></div>`;
      }
      return `<div class="sd-view">${renderSessionOverview(sess)}</div>`;
    }

    function render() {
      // Preserve focus & cursor position on active input/textarea across re-renders
      const activeEl = document.activeElement;
      const focusKey = activeEl && root.contains(activeEl) ? activeEl.getAttribute("data-input") : null;
      const selStart = focusKey && typeof activeEl.selectionStart === "number" ? activeEl.selectionStart : null;
      const selEnd = focusKey && typeof activeEl.selectionEnd === "number" ? activeEl.selectionEnd : null;

      const sess = activeSession();
      const activePreset = currentPresetId();

      const presetsHtml = t.presets
        .map(
          (p) =>
            `<button type="button" class="demo-preset-btn${activePreset === p.id ? " is-active" : ""}" data-act="open-preset" data-preset="${p.id}">${esc(p.label)}</button>`
        )
        .join("");

      const topTabs = [
        ["scope", "Scope"],
        ["capture", "Capture"],
        ["map", "Map"],
        ["scan", "Scan"],
        ["replay", "Replay"],
        ["fuzzer", "Fuzzer"],
        ["sequence", "Sequence"],
        ["tools", "Tools"],
        ["logger", "Logger"],
      ];

      root.innerHTML = `
        <div class="demo-bar">
          <div class="demo-bar-meta">
            <span class="demo-bar-label"><span class="demo-bar-dot" aria-hidden="true"></span>${esc(t.liveLabel)}</span>
            <span class="demo-bar-hint">${esc(t.hint)}</span>
          </div>
          <div class="demo-presets" role="toolbar" aria-label="Demo presets">
            ${presetsHtml}
            <button type="button" class="demo-preset-btn demo-reset-btn" data-act="reset-demo">${esc(t.reset)}</button>
          </div>
        </div>
        <p class="demo-notice">${esc(t.notice)}</p>
        <div class="sd-app${state.sidebarCollapsed ? " is-sidebar-collapsed" : ""}" role="region" aria-label="Interactive Sniper workspace">
          <div class="sd-body">
            ${renderSidebar(sess)}
            ${
              !state.sidebarCollapsed
                ? '<button type="button" class="sd-sidebar-backdrop" data-act="close-sidebar" aria-label="Close sessions sidebar" tabindex="-1"></button>'
                : ""
            }
            <div class="sd-main">
              <div class="sd-topbar">
                <div class="sd-nav-left" role="tablist">
                  <button type="button" class="sd-sidebar-toggle" data-act="toggle-sidebar" title="Toggle sessions sidebar" aria-label="Toggle sessions sidebar">◧</button>
                  ${topTabs
                    .map(
                      ([id, label]) =>
                        `<button type="button" role="tab" aria-selected="${state.topTab === id}" class="sd-top-tab${state.topTab === id ? " is-active" : ""}" data-act="top-tab" data-tab="${id}">${label}</button>`
                    )
                    .join("")}
                </div>
                <div class="sd-top-right">
                  <span class="sd-proxy-pill"><span class="sd-proxy-dot"></span>PROXY :${sess.port || 18958}</span>
                  <span class="sd-ver-tag">v0.4.6</span>
                  <button type="button" class="sd-browser-btn" data-act="open-browser" title="Simulate a browser request through the proxy">Open browser</button>
                  <span class="sd-brand-ribbon" aria-hidden="true">SNIPER</span>
                </div>
              </div>
              ${renderMainContent(sess)}
            </div>
          </div>
          <div class="sd-eventbar">
            <button type="button" class="sd-eventbar-toggle" data-act="toggle-events">
              <span><strong>Event log</strong> &nbsp; ${state.events.length} entries${state.events[0] ? ` · ${esc(state.events[0].msg)}` : ""}</span>
              <span>${state.eventsOpen ? "▾" : "▴"}</span>
            </button>
            ${
              state.eventsOpen
                ? `<div class="sd-eventbar-list">${state.events
                    .map((e) => `<div class="sd-event-entry"><span>${esc(e.time)}</span> <strong>[${esc(e.tag)}]</strong> ${esc(e.msg)}</div>`)
                    .join("")}</div>`
                : ""
            }
          </div>
          <div class="sd-toast" role="status" aria-live="polite"></div>
        </div>
        <div class="demo-caption">
          <span>${esc(t.captionLeft)}</span>
          <span>${esc(t.captionRight)}</span>
        </div>`;

      if (focusKey) {
        const nextEl = root.querySelector(`[data-input="${focusKey}"]`);
        if (nextEl) {
          nextEl.focus();
          if (selStart !== null && typeof nextEl.setSelectionRange === "function") {
            try {
              nextEl.setSelectionRange(selStart, selEnd);
            } catch (_) {}
          }
        }
      }
    }

    // -------------------------------------------------------------------------
    // Delegated Event Handlers
    // -------------------------------------------------------------------------
    root.addEventListener("click", (ev) => {
      const target = ev.target.closest("[data-act]");
      if (!target) return;
      const act = target.getAttribute("data-act");
      const sess = activeSession();

      switch (act) {
        case "open-preset":
          openPreset(target.getAttribute("data-preset"), false);
          break;
        case "reset-demo":
          clearTimeout(fuzzTimer);
          clearTimeout(scanTimer);
          state = buildInitialState();
          render();
          showToast(t.toasts.reset);
          break;
        case "toggle-sidebar":
          state.sidebarCollapsed = !state.sidebarCollapsed;
          render();
          break;
        case "close-sidebar":
          state.sidebarCollapsed = true;
          render();
          break;
        case "top-tab":
          state.topTab = target.getAttribute("data-tab");
          if (window.innerWidth <= 860 && target.closest(".sd-sidebar")) {
            state.sidebarCollapsed = true;
          }
          render();
          break;
        case "capture-sub":
          state.captureSub = target.getAttribute("data-sub");
          render();
          break;
        case "select-session":
          state.activeSessionId = target.getAttribute("data-id");
          const nextSess = activeSession();
          state.selectedTxId = nextSess.transactions[nextSess.transactions.length - 1]?.id || null;
          state.selectedFindingId = nextSess.findings[0]?.id || null;
          if (window.innerWidth <= 860) {
            state.sidebarCollapsed = true;
          }
          pushEvent("SESSION", `Switched to session "${nextSess.name}"`);
          render();
          break;
        case "new-session": {
          const idx = state.sessions.length + 1;
          const id = "scratch-" + idx;
          state.sessions.push({
            id,
            name: `Session ${idx}`,
            group: target.getAttribute("data-group") || "Default",
            port: 18960 + idx,
            active: true,
            cli: false,
            diskSize: "12 KB",
            lastCapture: "No traffic yet",
            scope: { include: ["*.example.com"], exclude: [] },
            transactions: [],
            findings: [],
          });
          state.activeSessionId = id;
          state.selectedTxId = null;
          if (window.innerWidth <= 860) {
            state.sidebarCollapsed = true;
          }
          pushEvent("SESSION", `Created session "Session ${idx}"`);
          render();
          showToast(t.toasts.sessionCreated);
          break;
        }
        case "open-browser":
          simulateBrowserTraffic();
          break;
        case "toggle-events":
          state.eventsOpen = !state.eventsOpen;
          render();
          break;
        case "select-tx":
          state.selectedTxId = Number(target.getAttribute("data-id"));
          render();
          break;
        case "sort-http": {
          const k = target.getAttribute("data-key");
          if (state.httpSortKey === k) {
            state.httpSortDir = state.httpSortDir === "asc" ? "desc" : "asc";
          } else {
            state.httpSortKey = k;
            state.httpSortDir = "asc";
          }
          render();
          break;
        }
        case "toggle-http-scope":
          state.httpInScope = !state.httpInScope;
          render();
          break;
        case "toggle-http-findings":
          state.httpFindingsOnly = !state.httpFindingsOnly;
          render();
          break;
        case "toggle-capturing":
          state.capturing = !state.capturing;
          pushEvent("CAPTURE", state.capturing ? "HTTP capturing resumed" : "HTTP capturing paused");
          render();
          break;
        case "req-mode":
          state.reqMode = target.getAttribute("data-mode");
          render();
          break;
        case "res-mode":
          state.resMode = target.getAttribute("data-mode");
          render();
          break;
        case "toggle-notes":
          state.notesOpen = !state.notesOpen;
          render();
          break;
        case "set-tx-tag": {
          const tx = sess.transactions.find((x) => x.id === state.selectedTxId);
          if (tx) {
            tx.tag = target.getAttribute("data-tag") || "";
            render();
          }
          break;
        }
        case "tx-to-replay": {
          const tx = sess.transactions.find((x) => x.id === state.selectedTxId);
          if (tx) sendTxToReplay(tx);
          break;
        }
        case "tx-to-fuzzer": {
          const tx = sess.transactions.find((x) => x.id === state.selectedTxId);
          if (tx) sendTxToFuzzer(tx);
          break;
        }
        case "tx-to-jwt": {
          const tx = sess.transactions.find((x) => x.id === state.selectedTxId);
          const jwt = tx ? extractJwtFromRequest(tx.req) : null;
          if (jwt) {
            state.toolsJwtInput = jwt;
            state.topTab = "tools";
            state.toolsSub = "jwt";
            render();
            showToast(t.toasts.sentJwt);
          }
          break;
        }
        // Intercept
        case "toggle-intercept":
          state.interceptEnabled = !state.interceptEnabled;
          pushEvent("INTERCEPT", state.interceptEnabled ? "Request intercept enabled" : "Request intercept disabled");
          render();
          break;
        case "toggle-intercept-scope":
          state.interceptInScope = !state.interceptInScope;
          render();
          break;
        case "select-intercept":
          state.selectedInterceptId = target.getAttribute("data-id");
          render();
          break;
        case "queue-sample": {
          const id = "int-" + Date.now();
          state.interceptQueue.push({
            id,
            host: "api.example.com",
            method: "POST",
            path: "/v1/cart",
            time: nowClock(),
            raw: [
              "POST /v1/cart HTTP/1.1",
              "host: api.example.com",
              "origin: https://www.example.com",
              "content-type: application/json",
              `authorization: Bearer ${SAMPLE_JWT}`,
              "",
              '{"product_id": 43, "quantity": 1, "coupon": "WELCOME10"}',
            ].join("\n"),
          });
          state.selectedInterceptId = id;
          pushEvent("INTERCEPT", "Held sample POST https://api.example.com/v1/cart");
          render();
          break;
        }
        case "intercept-drop": {
          const idx = state.interceptQueue.findIndex((q) => q.id === state.selectedInterceptId);
          if (idx >= 0) {
            const [dropped] = state.interceptQueue.splice(idx, 1);
            state.selectedInterceptId = state.interceptQueue[0]?.id || null;
            pushEvent("INTERCEPT", `Dropped ${dropped.method} ${dropped.host}${dropped.path}`);
            render();
            showToast(t.toasts.dropped);
          }
          break;
        }
        case "intercept-forward": {
          const idx = state.interceptQueue.findIndex((q) => q.id === state.selectedInterceptId);
          if (idx >= 0) {
            const [item] = state.interceptQueue.splice(idx, 1);
            state.selectedInterceptId = state.interceptQueue[0]?.id || null;
            const parsed = parseRawRequestText(item.raw, item.host);
            const simRes = simulateUpstreamResponse(parsed);
            const newTx = {
              id: state.nextTxId++,
              host: parsed.host,
              method: parsed.method,
              path: parsed.path,
              status: simRes.status,
              modified: true,
              tag: "amber",
              note: "Edited and forwarded from Intercept.",
              time: nowClock(),
              durationMs: simRes.durationMs,
              req: { method: parsed.method, path: parsed.path, headers: parsed.headers, body: parsed.body },
              res: { status: simRes.status, headers: simRes.headers, body: simRes.body },
            };
            sess.transactions.push(newTx);
            sess.lastCapture = "Just now · " + newTx.time;
            state.selectedTxId = newTx.id;
            pushEvent("INTERCEPT", `Forwarded #${newTx.id} ${newTx.method} ${newTx.path} → HTTP ${newTx.status}`);
            render();
            showToast(t.toasts.forwarded);
          }
          break;
        }
        // Replace
        case "toggle-replace": {
          const r = state.replaceRules.find((x) => x.id === target.getAttribute("data-id"));
          if (r) {
            r.enabled = !r.enabled;
            render();
          }
          break;
        }
        case "delete-replace":
          state.replaceRules = state.replaceRules.filter((x) => x.id !== target.getAttribute("data-id"));
          render();
          break;
        // Findings
        case "select-finding":
          state.selectedFindingId = target.getAttribute("data-id");
          render();
          break;
        case "toggle-finding-scope":
          state.findingInScope = !state.findingInScope;
          render();
          break;
        case "rescan-findings":
          pushEvent("SCANNER", `Rescanned ${sess.transactions.length} transactions (${sess.findings.length} findings)`);
          render();
          showToast(t.toasts.rescanDone);
          break;
        case "finding-to-replay": {
          const f = sess.findings.find((x) => x.id === state.selectedFindingId);
          const tx = f && sess.transactions.find((x) => x.id === f.txId);
          if (tx) sendTxToReplay(tx);
          break;
        }
        case "finding-to-fuzzer": {
          const f = sess.findings.find((x) => x.id === state.selectedFindingId);
          const tx = f && sess.transactions.find((x) => x.id === f.txId);
          if (tx) sendTxToFuzzer(tx);
          break;
        }
        case "finding-jump": {
          const f = sess.findings.find((x) => x.id === state.selectedFindingId);
          if (f) {
            state.selectedTxId = f.txId;
            state.topTab = "capture";
            state.captureSub = "http";
            render();
          }
          break;
        }
        // Map
        case "map-sub":
          state.mapSub = target.getAttribute("data-sub");
          render();
          break;
        case "map-zoom": {
          const d = Number(target.getAttribute("data-delta") || 0);
          state.mapZoom = Math.max(0.65, Math.min(1.25, +(state.mapZoom + d).toFixed(2)));
          render();
          break;
        }
        case "toggle-map-scope":
          state.mapInScope = !state.mapInScope;
          render();
          break;
        case "select-origin":
          state.mapSelectedOrigin = target.getAttribute("data-id");
          render();
          break;
        case "map-ins-tab":
          state.mapInspectorTab = target.getAttribute("data-tab");
          render();
          break;
        case "toggle-map-link": {
          const k = target.getAttribute("data-link");
          state.mapLinks[k] = !state.mapLinks[k];
          render();
          break;
        }
        case "jump-tx": {
          const id = Number(target.getAttribute("data-id"));
          if (sess.transactions.some((x) => x.id === id)) {
            state.selectedTxId = id;
          } else {
            state.activeSessionId = "shop-checkout";
            state.selectedTxId = id;
          }
          state.topTab = "capture";
          state.captureSub = "http";
          render();
          break;
        }
        case "copy-mermaid":
          copyText(
            [
              "sequenceDiagram",
              "  Client->>www.example.com: GET /login",
              "  www.example.com-->>Client: 302 auth.example.org/authorize",
              "  Client->>auth.example.org: POST /login",
              "  auth.example.org-->>Client: 302 www.example.com/callback",
              "  Client->>api.example.com: POST /v1/cart (201)",
            ].join("\n")
          );
          break;
        // Scan
        case "start-scan":
          runActiveScan();
          break;
        case "select-scan":
          state.selectedScanId = target.getAttribute("data-id");
          render();
          break;
        case "toggle-scan-daily":
          state.scanUpdateDaily = !state.scanUpdateDaily;
          render();
          break;
        case "toggle-scan-auto":
          state.scanAutoScan = !state.scanAutoScan;
          render();
          break;
        case "toggle-scan-matched":
          state.scanMatchedOnly = !state.scanMatchedOnly;
          render();
          break;
        // Replay
        case "select-replay-tab":
          state.activeReplayTabId = target.getAttribute("data-id");
          render();
          break;
        case "close-replay-tab": {
          const cid = target.getAttribute("data-id");
          state.replayTabs = state.replayTabs.filter((x) => x.id !== cid);
          // The app always shows a tab's ×; closing the last one leaves a fresh
          // tab rather than an empty strip the demo has no screen for.
          if (!state.replayTabs.length) state.replayTabs.push(newReplayTab());
          if (state.activeReplayTabId === cid) state.activeReplayTabId = state.replayTabs[0].id;
          render();
          break;
        }
        case "new-replay-tab": {
          const nt = newReplayTab();
          state.replayTabs.push(nt);
          state.activeReplayTabId = nt.id;
          render();
          break;
        }
        case "replay-send": {
          const tab = state.replayTabs.find((x) => x.id === state.activeReplayTabId);
          if (tab) {
            const parsed = parseRawRequestText(tab.rawReq, tab.host);
            const simRes = simulateUpstreamResponse(parsed);
            tab.history = tab.history.slice(0, tab.historyIdx + 1);
            tab.history.push({ status: simRes.status, durationMs: simRes.durationMs, res: simRes });
            tab.historyIdx = tab.history.length - 1;
            pushEvent("REPLAY", `Sent ${parsed.method} ${tab.host}${parsed.path} → HTTP ${simRes.status} (${simRes.durationMs} ms)`);
            render();
          }
          break;
        }
        case "replay-prev": {
          const tab = state.replayTabs.find((x) => x.id === state.activeReplayTabId);
          if (tab && tab.historyIdx > 0) {
            tab.historyIdx--;
            render();
          }
          break;
        }
        case "replay-next": {
          const tab = state.replayTabs.find((x) => x.id === state.activeReplayTabId);
          if (tab && tab.historyIdx < tab.history.length - 1) {
            tab.historyIdx++;
            render();
          }
          break;
        }
        case "replay-res-mode":
          state.replayResMode = target.getAttribute("data-mode");
          render();
          break;
        case "replay-req-mode":
          state.replayReqMode = target.getAttribute("data-mode");
          render();
          break;
        // Fuzzer
        case "fuzz-add-marker": {
          const ta = root.querySelector('[data-input="fuzz-req"]');
          if (ta && ta.selectionEnd > ta.selectionStart) {
            const v = state.fuzzRawReq;
            state.fuzzRawReq = v.slice(0, ta.selectionStart) + "§" + v.slice(ta.selectionStart, ta.selectionEnd) + "§" + v.slice(ta.selectionEnd);
          } else if (!state.fuzzRawReq.includes("§")) {
            state.fuzzRawReq = state.fuzzRawReq.replace(/page=([^\s&]+)/, "page=§$1§");
          }
          render();
          break;
        }
        case "fuzz-clear-markers":
          state.fuzzRawReq = state.fuzzRawReq.replace(/§/g, "");
          render();
          break;
        case "fuzz-start":
          runFuzzer();
          break;
        case "fuzz-reset":
          clearTimeout(fuzzTimer);
          state.fuzzRunning = false;
          state.fuzzResults = [];
          state.selectedFuzzIdx = null;
          render();
          break;
        case "select-fuzz":
          state.selectedFuzzIdx = Number(target.getAttribute("data-idx"));
          render();
          break;
        case "sort-fuzz": {
          const k = target.getAttribute("data-key");
          if (state.fuzzSortKey === k) {
            state.fuzzSortDir = state.fuzzSortDir === "asc" ? "desc" : "asc";
          } else {
            state.fuzzSortKey = k;
            state.fuzzSortDir = "desc";
          }
          render();
          break;
        }
        // Tools
        case "tools-sub":
          state.toolsSub = target.getAttribute("data-sub");
          if (state.toolsSub === "hash") state.toolsHashes = null;
          render();
          break;
        case "copy-text":
          copyText(target.getAttribute("data-val") || "");
          break;
        // Scope
        case "rm-scope": {
          const kind = target.getAttribute("data-kind");
          const val = target.getAttribute("data-val");
          sess.scope[kind] = sess.scope[kind].filter((p) => p !== val);
          pushEvent("SCOPE", `Removed ${kind} pattern "${val}"`);
          render();
          break;
        }
      }
    });

    root.addEventListener("input", (ev) => {
      const el = ev.target;
      const key = el.getAttribute("data-input");
      if (!key) return;
      const val = el.value;
      const sess = activeSession();

      switch (key) {
        case "http-search":
          state.httpSearch = val;
          render();
          break;
        case "req-search":
          state.reqSearch = val;
          render();
          break;
        case "res-search":
          state.resSearch = val;
          render();
          break;
        case "tx-note": {
          const tx = sess.transactions.find((x) => x.id === state.selectedTxId);
          if (tx) tx.note = val;
          break;
        }
        case "intercept-raw": {
          const held = state.interceptQueue.find((q) => q.id === state.selectedInterceptId);
          if (held) held.raw = val;
          break;
        }
        case "finding-search":
          state.findingSearch = val;
          render();
          break;
        case "map-search":
          state.mapSearch = val;
          render();
          break;
        case "map-ep-search":
          state.mapEpSearch = val;
          render();
          break;
        case "scan-targets":
          state.scanTargets = val;
          break;
        case "replay-host": {
          const tab = state.replayTabs.find((x) => x.id === state.activeReplayTabId);
          if (tab) tab.host = val;
          break;
        }
        case "replay-port": {
          const tab = state.replayTabs.find((x) => x.id === state.activeReplayTabId);
          if (tab) tab.port = Number(val) || 443;
          break;
        }
        case "replay-req": {
          const tab = state.replayTabs.find((x) => x.id === state.activeReplayTabId);
          if (tab) {
            tab.rawReq = val;
            // Repaint only the layer under the textarea: a full render would
            // rebuild the textarea on every keystroke.
            const hl = root.querySelector('[data-hl="replay-req"]');
            if (hl) hl.innerHTML = renderCodeLines(val, { mode: state.replayReqMode, isReq: true, search: state.replayReqSearch });
            const meta = root.querySelector('[data-meta="replay-req-lines"]');
            if (meta) meta.textContent = `${val.split("\n").length} lines`;
          }
          break;
        }
        case "replay-req-search":
          state.replayReqSearch = val;
          render();
          break;
        case "replay-res-search":
          state.replayResSearch = val;
          render();
          break;
        case "fuzz-req":
          state.fuzzRawReq = val;
          break;
        case "fuzz-payloads":
          state.fuzzPayloads = val;
          break;
        case "tools-jwt":
          state.toolsJwtInput = val;
          render();
          break;
        case "tools-encode":
          state.toolsEncodeInput = val;
          render();
          break;
        case "tools-hash":
          state.toolsHashInput = val;
          state.toolsHashes = null;
          render();
          break;
        case "tools-json":
          state.toolsJsonInput = val;
          render();
          break;
        case "scope-test":
          state.scopeTestHost = val;
          render();
          break;
      }
    });

    root.addEventListener("change", (ev) => {
      const el = ev.target;
      const key = el.getAttribute("data-change");
      if (!key) return;
      if (key === "http-method") {
        state.httpMethod = el.value;
        render();
      } else if (key === "finding-sev") {
        state.findingSev = el.value;
        render();
      } else if (key === "finding-cat") {
        state.findingCat = el.value;
        render();
      } else if (key === "map-ep-method") {
        state.mapEpMethod = el.value;
        render();
      } else if (key === "replay-scheme") {
        const tab = state.replayTabs.find((x) => x.id === state.activeReplayTabId);
        if (tab) tab.scheme = el.value;
      } else if (key === "replay-version") {
        const tab = state.replayTabs.find((x) => x.id === state.activeReplayTabId);
        if (tab) tab.version = el.value;
      }
    });

    root.addEventListener("submit", (ev) => {
      const form = ev.target;
      const kind = form.getAttribute("data-submit");
      if (!kind) return;
      ev.preventDefault();
      const sess = activeSession();
      if (kind === "add-scope") {
        const list = form.getAttribute("data-kind");
        const val = (form.elements.pattern.value || "").trim();
        if (val && !sess.scope[list].includes(val)) {
          sess.scope[list].push(val);
          pushEvent("SCOPE", `Added ${list} pattern "${val}"`);
          render();
        }
      } else if (kind === "add-replace") {
        const search = (form.elements.search.value || "").trim();
        const replace = form.elements.replace.value || "";
        const note = (form.elements.note.value || "").trim() || "Custom rule";
        if (search) {
          state.replaceRules.push({ id: "r-" + Date.now(), enabled: true, scope: "request", search, replace, note });
          pushEvent("REPLACE", `Added rule "${search}" → "${replace}"`);
          render();
        }
      }
    });

    root.addEventListener("keydown", (ev) => {
      if (ev.key === "Escape" && !state.sidebarCollapsed && window.innerWidth <= 860) {
        state.sidebarCollapsed = true;
        render();
        return;
      }
      if (state.topTab !== "capture" || state.captureSub !== "http") return;
      if (ev.key !== "ArrowDown" && ev.key !== "ArrowUp") return;
      if (ev.target && /INPUT|TEXTAREA|SELECT/.test(ev.target.tagName)) return;
      const rows = getFilteredTransactions(activeSession());
      if (!rows.length) return;
      const idx = rows.findIndex((r) => r.id === state.selectedTxId);
      const next = ev.key === "ArrowDown" ? Math.min(rows.length - 1, idx + 1) : Math.max(0, idx - 1);
      if (next !== idx) {
        ev.preventDefault();
        state.selectedTxId = rows[next].id;
        render();
      }
    });

    let lastDrawerMode = window.innerWidth <= 860;
    window.addEventListener("resize", () => {
      const nextDrawerMode = window.innerWidth <= 860;
      if (nextDrawerMode !== lastDrawerMode) {
        lastDrawerMode = nextDrawerMode;
        state.sidebarCollapsed = nextDrawerMode;
        render();
      }
    });

    render();

    // Wire external "Try live" buttons in #tour cards
    document.querySelectorAll("[data-demo-jump]").forEach((btn) => {
      btn.addEventListener("click", () => {
        openPreset(btn.getAttribute("data-demo-jump"), true);
      });
    });

    window.SniperDemo = {
      openPreset: (id) => openPreset(id, true),
    };
  }

  document.addEventListener("DOMContentLoaded", () => {
    const mount = document.getElementById("sniper-demo");
    if (mount) mountDemo(mount);
  });
})();
