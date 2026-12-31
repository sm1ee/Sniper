# Sniper Architecture

**English** · [한국어](ko/architecture.md) · [日本語](ja/architecture.md) · [简体中文](zh-cn/architecture.md) · [Español](es/architecture.md)

## Design

Sniper is a local traffic proxy built around direct capture:

- traffic enters through a dedicated proxy listener
- captured transactions are normalized into one in-memory store
- a separate UI/API listener renders records and detail panels
- a local certificate authority bootstraps trust through a dedicated `sniper` host
- a session registry isolates traffic, rules and runtime settings per workspace
- new features should plug into the shared transaction model through explicit
  stages (accept, normalize, intercept, forward, post-process, persist/publish),
  not into socket logic

Rust gives low memory overhead and good concurrency for proxy I/O, a single
deployable binary, and strong type boundaries between capture, storage and
UI/API. The core can grow into high-volume workflows without a rewrite.

| Layer | Technology |
|---|---|
| Core | Rust: proxy, MITM, TLS, session management |
| HTTP | `hyper` + `tokio` async runtime |
| TLS | `rustls` + `rcgen` for on-the-fly certificate generation |
| UI server | `axum` serving the embedded SPA |
| Frontend | Vanilla JS and CSS, no framework and no build step |
| Desktop shell | Native WebView (`wry`) |

## System layout

```mermaid
flowchart LR
    Client["Browser / CLI / Mobile App"] --> Proxy["Proxy Listener (:8080)"]
    Proxy --> Capture["Transaction Normalizer"]
    Capture --> Store["Active Session Stores"]
    SessionRegistry["Session Registry + Disk Snapshots"] --> Store
    Store --> API["UI/API Listener (:23001)"]
    API --> UI["Desktop UI + Session Workspace"]
    Proxy -. bootstrap .-> SpecialHost["sniper / certificate portal"]
    SpecialHost --> CA["Persistent Root CA"]
```

In desktop mode the same core runs in one process behind a native window. An
embedded WebView talks to a local UI/API listener on an automatic port, and that
listener shares the in-memory ring buffer and event bus with the proxy. The shell
uses WebKit on macOS and WebView2 on Windows. The WebView2 profile lives under
the data directory, so an installation in a read-only application folder still
works.

## Modules

- `src/proxy.rs`: accepts HTTP proxy traffic, forwards plain HTTP upstream,
  terminates `CONNECT` for HTTPS MITM, and terminates `CONNECT sniper:443`
  locally to serve the certificate portal.
- `src/certificate.rs`, `src/special_host.rs`: the persistent root CA and the
  `http://sniper` / `https://sniper` portal that serves it as PEM and DER.
- `src/store.rs`: a bounded ring buffer of transactions that emits live events
  to the UI.
- `src/session.rs`: session metadata and the active workspace; persists each
  session's settings, records, WebSockets, rules and fuzzer records under
  `data_dir/sessions/<session-id>`.
- `src/session_ports.rs`: a loopback proxy port that records into one session,
  whichever session is active, so several sessions capture at once. Each open
  port holds its session's one writable context, and its requests use that
  directly. A number is given once, from 18081 up, and kept in
  `session-ports.json` until the session is deleted. The module also keeps the
  one list of Sniper's own listeners that every guard against a connection
  leading back into Sniper reads. The design is in
  [the session ports design](superpowers/specs/2026-11-19-session-proxy-ports-design.md).
- `src/model.rs`: the transaction schema shared by the proxy, the API and other
  tooling.
- `src/unread.rs`: which hosts a session was to read over HTTPS and could not,
  and why. The store keeps it up to date as rows come.
- `src/graphql.rs`: the operations of a GraphQL request, by name and kind. The
  store reads them once, when a request is recorded; HTTP, the map, Check access
  and Not called use what it kept.
- `src/scanner.rs`: the passive vulnerability scanner.
- `src/intercept.rs`, `src/match_replace.rs`: the request intercept queue and
  the Replace rules.
- `src/fuzzer.rs`, `src/websocket.rs`: the payload fuzzer engine and WebSocket
  capture. `src/fuzzer/odd.rs` finds the results that answered unlike the others.
- `src/import.rs`, `src/import/`: files that a person brings into a session. The
  requests of a HAR file or of Burp's Save items go into the store as captured ones,
  and the endpoints of an API definition or a GraphQL schema into the list of what
  nobody called.
- `src/access.rs`, `src/access/`, `web/access.js`: Check access. `plan.rs` chooses
  one request for each endpoint, `access.rs` sends it as each account, and
  `verdict.rs` judges the answers by `response_changes.rs`. `cache.rs` asks as the
  owner at a random address that a cache may keep, then signed out at the same one and
  at one that the owner never asked for.
- `src/access/change.rs`, `web/check-change.js`: Replay's Check change. Two looks
  as the owner, one write as another account, and a look: what the owner is given
  tells whether the write took effect, not what the write answered. With
  `src/access/change/also.rs` the write also has fields that the look shows and it
  lacks, such as a role, and the verdict is about those. With
  `src/access/change/forged.rs` it goes out as a page of another site can have a
  browser send it. Then there is no verdict: it says what the write was answered, what
  changed, and what such a page has to know.
- `src/access/around.rs`, `web/around.js`: Try ways around. A refused GET goes out
  with its path written in other ways, and so does a path that does not exist: only
  where the two get something else is it a way through.
- `src/access/other_site.rs`, `web/other-site.js`: Try as another site. A signed-in
  request goes out as the page of another site would send it. The origin that the answer
  allows, the `Set-Cookie` of the cookie and the answer signed out tell together
  whether such a page gets the data. Before a write `src/access/other_site/writes.rs`
  asks by OPTIONS, and sends it once at most.
- `src/access/token.rs`, `web/check-token.js`: Check token. A GET that a JWT signs in
  goes out with tokens that nobody signed. One that is taken counts only where the
  answer is not given without the token, and a broken one or none is refused.
- `src/access/inputs.rs`, `web/inputs.js`: Check inputs. Each value of a request
  goes out with one sign and with two of it. Only what reads the sign as more than
  text answers the first in another way than the second. A password or a code in it goes
  out as it was captured, after a yes, and the check ends where the request as it is gets
  another answer than the captured one. Where a value is read as a
  path, `/etc/passwd` is asked for, and the file in the answer is the proof: in what
  can change data `/proc/version`, which nothing can change. In a
  sign-in, an operator such as `{"$eq":"bob"}` counts beside one that no database
  knows. Where the
  answer leads to a value, the proof is that a browser would go to another host, and
  where a header has it, that a line break makes a new header. With OAST on, a value
  that can be an address goes out with one at the OAST server, and a callback shows
  the call. An XML body also goes out with a DOCTYPE, whose entity names a file of the
  system or an address: the proof is the file in the answer, or a callback. An address in
  an entity that nothing uses must get none.
- `src/access/params.rs`: Guess parameters, in the dialog of Check inputs. Many names
  go out in one request, and a group that is answered in another way is halved until
  one is left. A made-up name beside it shows that any name does not do the same.
- `src/at_once.rs`, `web/at-once.js`: Replay's Send at once. Each request goes
  out as Replay sends it, and a hook in the vendored reqwest keeps its end back
  until the others are there. `src/access/change/at_once.rs` looks at a page
  before and after them, and says what changed there.
- `src/report.rs`: a finding as Markdown, for the menu in Findings, `sniper-cli` and
  the agent.
- `src/response_changes.rs`, `web/replay-changes.js`: what differs between two
  responses. Replay's Changes button, `sniper-cli` and the agent ask the same
  function; the window only finds the place of each change in the text it shows.
- `src/tcp_capture.rs`, `web/tcp-capture.js`: the TCP and UDP relay. Each
  session's listeners relay to one target each, on loopback or, for listed
  devices, every interface; they can decrypt TLS with Sniper's CA. The proxy
  hands it CONNECT tunnels that carry no HTTP, decrypted where they are in TLS,
  and passthrough tunnels (`serve_connect_tunnel` in `src/proxy.rs`). It records each
  direction's reads with bounded previews, holds read ranges for Intercept,
  replays a conversation, and keeps one record per connection under the
  session's `tcp-history/`.
- `src/agent.rs`, `src/agent/` and `web/agent.js`: the agent beside a
  session. Sniper runs the installed Claude Code, Codex, OMP or OpenCode with its
  own tools switched off; it reaches Sniper through `sniper-cli mcp` with a token of that
  run. The server decides what may be sent, by the session's setting, Scope and
  the person's answer, and looks again just before sending. See
  [Agent panel](integrations/agent-panel.md).
- `src/service_map*.rs`, `web/service-map.js`: the Service Map, a bounded,
  on-demand projection of retained history. It starts no network discovery and
  keeps no persistent index; see [Service Map](integrations/service-map.md).
- `src/api.rs`: the record and detail APIs, the embedded UI, root CA downloads,
  and authentication for a non-loopback UI listener.
- `src/bin/sniper-desktop.rs`: runs the proxy and UI listeners in one process
  and opens the UI in a native window.
- `src/bin/sniper-cli.rs`: the JSON-first CLI.
- `src/platform.rs`: the data directory shared by desktop, server and CLI, plus
  Windows file locks, process identity and persistence operations.
- `web/`: the frontend SPA. A window shows one session, which need not be the
  one the proxy listener records into: it reads and writes by session id, and
  a click on a session changes what the window shows and nothing else.
- `packaging/macos/`, `packaging/skills/`: the `.app` and `.dmg` packaging
  scripts, and the Claude and Codex skill templates.

## UI access

Same-machine UI clients are trusted, so the desktop shell and `sniper-cli` need
no credentials. A non-loopback UI listener authenticates clients from other
hosts before it serves assets or API routes. The bootstrap token is generated in
memory, printed once at startup and consumed on first use. It is exchanged for an
HttpOnly, SameSite session cookie that expires with the server process.

## Persistence

File contents are synced before replacement. Unix also syncs the parent
directory; Windows has no equivalent, so it uses write-through renames. On
Windows, journal workers close their handles before acknowledging commands,
because an open journal blocks renaming its session directory for deletion.
Rotation uses a separate writable handle because an append-only handle cannot
truncate a file. Snapshot rewrites close their source reader before replacing
the file.

### Workspace and preference recovery

The loader checks the workspace copies in descending revision order and uses
the first valid one. At the same revision, `workspace.json` wins, followed by
`state.json` and the copy in `snapshot.json`. `state.json` has a copy only
while `workspace.json` is missing or older. A `state.json` older than
`snapshot.json` stays excluded for compatibility with older builds. A valid
newer workspace with no tabs keeps them closed.

A writable load preserves a damaged standalone workspace as
`.workspace.corrupt-<UUID>.json` before falling back. Read-only loads leave the
files in place. An I/O error reading a session JSON file or a failed backup
stops the load so a subsequent save cannot overwrite the only copy.

For `ui-settings.json`, the writer owns the save through file replacement,
in-memory publication and directory sync, even if the window disconnects.
A directory sync failure is reported to the caller. Subsequent changes still
use the revision already visible on disk.

### Interrupted session deletion

Deleting a session moves its storage into a `.deleted-<session UUID>-<UUID>`
quarantine, then commits the registry tombstone. If Sniper ends between the two,
or if that registry write and the rollback both fail, the registry still lists
the session. That deletion was never committed, and the next startup puts the
folder back. If the session has a folder of its own again, it keeps it, and the
one moved aside comes back as a recovered session. Quarantines from a committed
deletion are cleaned up.

Beside a missing, corrupt or incomplete registry, nothing says whether a
deletion was committed. Startup then refuses to run and changes nothing. To
recover, stop Sniper and back up the whole sessions directory first. Then rename
the quarantine back to `<session UUID>` to keep the session, or move it away.

A session that does not open does not stop the others. If it was the active one,
Sniper starts with the one opened last before it. The window says so when it
loads, and the Logger names the one that did not open. The next start tries that
one first again, unless another session was made active meanwhile.

## HTTP history search

The desktop history adds `search_headers=true` to its page reads, so quick and
advanced searches also match complete request and response header names and
values. A match never crosses the boundary between metadata and headers. Plain
header matching ignores ASCII case unless case-sensitive search is on. The store
caches a case-preserving and an ASCII-folded header string per record, without
loading bodies, at a memory and payload cost proportional to header size. UI
pages and live summaries carry that text. The authenticated UI event stream
carries full headers, because the UI filters rows locally. The text is never
persisted or written to event logs, and default list responses stay
metadata-only.

## Bootstrap and trust flow

```mermaid
flowchart LR
    User["User in browser/device"] --> Proxy["Sniper proxy"]
    Proxy --> Special["http://sniper or https://sniper"]
    Special --> Download["PEM / DER root CA download"]
    Download --> Trust["Trust certificate in OS/browser"]
    Trust --> MITM["HTTPS MITM for target hosts"]
```

Sniper generates one local root CA and reuses it across restarts. The GUI and
the `sniper` host both export it, and it is used at once for HTTPS MITM on any
host.

## Known tradeoffs

- Request bodies are fully collected before they are forwarded. A gRPC call's
  is not, unless Intercept or a Replace rule needs it.
- HTTPS MITM speaks HTTP/1.1 to the client side, except to a client that offers
  HTTP/2 alone, as gRPC clients do.
- The calls of one HTTP/2 client share a connection to the server. A call over
  the server's limit waits there, and has no row until it is answered or its
  client gives up.
