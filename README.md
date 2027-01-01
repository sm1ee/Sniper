<p align="center">
  <img src="web/sniper-logo-wide.png" width="360" alt="Sniper — open-source web proxy for macOS and Windows" />
</p>

<p align="center">
  <strong>Open-source intercepting proxy for web security testing on macOS, Windows and Linux</strong><br/>
  One Rust binary with the UI built in.
</p>

<p align="center">
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/release-latest-d4a017?style=flat-square&labelColor=1c1c1c" alt="Release" /></a>
  <img src="https://img.shields.io/badge/lang-Rust-orange?style=flat-square&logo=rust" alt="Rust" />
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-macOS-blue?style=flat-square&logo=apple" alt="macOS" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Windows-blue?style=flat-square" alt="Windows" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Debian_13-blue?style=flat-square&logo=debian" alt="Debian 13" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green?style=flat-square" alt="MIT License" /></a>
</p>

<p align="center">
  <strong>English</strong> ·
  <a href="docs/readme/README.ko.md">한국어</a> ·
  <a href="docs/readme/README.ja.md">日本語</a> ·
  <a href="docs/readme/README.zh-CN.md">简体中文</a> ·
  <a href="docs/readme/README.es.md">Español</a>
</p>

<p align="center">
  <a href="https://smlee.io/Sniper/#sniper-demo"><strong>▶ Try the live demo</strong></a><br/>
  <sub>Click through Intercept, Replay, Fuzzer and more in your browser without installing anything. It runs on mock data, so it may differ from the real app.</sub>
</p>

<p align="center">
  <img src="web/screenshot.png" width="800" alt="Sniper's HTTP history with synthetic example.com traffic: the session list with a pinned session and two groups, a POST /v1/cart request with a color and a note, and its request and response" />
</p>

<p align="center">
  <img src="web/screenshot-agent.png" width="800" alt="HTTP with the Agent panel open: a question about the cart, what the agent read, its answer, and a card that asks before it sends a request to api.example.com" />
</p>

<p align="center">
  <img src="web/screenshot-map.png" width="800" alt="The Map tool on the same traffic: the browser and curl clients, the shop's origins with the servers, frameworks and sign-in each one shows, and www.example.com's endpoints in the inspector" />
</p>

<p align="center">
  <img src="web/architecture.svg" width="800" alt="How Sniper fits together: browsers, an operator and AI agents reach the same Sniper core through the MITM proxy, which has a port for each session, the desktop app, its Agent panel, which runs Claude Code, Codex, OMP or OpenCode beside a session, and sniper-cli, and the core records into several sessions side by side and writes each one to disk" />
</p>

---

## What is Sniper?

Sniper captures, holds, edits and replays the HTTP and HTTPS traffic between a
browser and the sites you test. It runs on macOS, Windows and Linux (Debian 13)
as one Rust binary with the UI built in. `sniper-cli` runs the same operations
as JSON, so scripts and coding agents such as Claude Code and Codex can use it
too.

## Install

### macOS

Install with Homebrew, which also puts `sniper-cli` on your `PATH`:

```bash
brew install --cask sm1ee/tap/sniper
```

Or download the latest `.dmg` from
[Releases](https://github.com/sm1ee/Sniper/releases/latest) and drag Sniper to
Applications. Releases are ad-hoc signed, not notarized, so the first launch may
need **Open Anyway** under System Settings ▸ Privacy & Security.

### Windows

Download the latest `-setup.exe` from
[Releases](https://github.com/sm1ee/Sniper/releases/latest) and run it, or
extract the portable `.zip` and open `sniper-desktop.exe` (Windows x64).
Releases are not code-signed, so check each file against the `.sha256` beside it
with `Get-FileHash` first. [Windows setup](packaging/windows/README.md) covers
WebView2 and runtime prerequisites, HTTPS certificates and building from source.

### Linux

Debian 13 (trixie) on x86_64 with X11 is supported from v0.3.1. Download the
`.deb` or the portable `.tar.gz` from the
[latest release](https://github.com/sm1ee/Sniper/releases/latest) and check it
against its `.sha256`. Ubuntu, other distributions and Debian versions, ARM,
native Wayland and XWayland are not supported.
[Linux installation](packaging/linux/README.md) lists the GTK 3 and
WebKitGTK 4.1 requirements and how to build from source.

### Without a window

The headless server runs the proxy and serves the UI at `http://127.0.0.1:23001`
with no window: `sniper-server` on macOS (inside the app, and on your `PATH`
with Homebrew), `sniper` on Windows and Linux. `sniper-cli` finds it through the
data directory. It stays in the foreground, so put it in the background yourself:

```bash
nohup sniper-server > ~/sniper-server.log 2>&1 &
```

One runtime uses a data directory at a time. To run it beside the desktop app,
give it its own `SNIPER_DATA_DIR`.

### Build from source

```bash
cargo run --bin sniper-desktop   # Desktop app
cargo run --bin sniper           # Headless proxy + UI server
cargo run --bin sniper-cli       # CLI
cargo test                       # Tests
node --test tests/*.test.cjs      # Fixture-only frontend regressions (Node.js 18+)
./packaging/macos/release-macos.sh   # macOS .app + .dmg
```

## Quick start

1. Download and open Sniper.
2. Click **Open browser** in the top bar. That browser already sends its traffic
   through Sniper and trusts Sniper's certificate
   ([which browsers](docs/guides/http-debugging.md#or-open-a-browser-that-is-already-wired)).
   To use your own browser, set its HTTP proxy (not SOCKS) to `127.0.0.1:8080`
   and visit `https://sniper` to download and trust the root CA.
3. Browse. Requests appear in HTTP history.

Defaults: the proxy on `127.0.0.1:8080`, the headless server's UI on `127.0.0.1:23001`.

## Features

| Category | What you get |
|---|---|
| **Proxy** | HTTP forwarding, HTTPS MITM, gRPC calls, upstream HTTP/SOCKS5 proxy chain with login, persistent root CA, `https://sniper` certificate page. **Connect elsewhere** sends a host to another server and leaves its name in the request and in TLS |
| **Browsers** | One click opens a browser wired to the proxy and CA, which an AI agent can also drive |
| **Capture** | HTTP history, WebSocket sessions whose frames you can search, intercept queue, HTML and image responses rendered in a sandbox. **hosts not read** lists the hosts whose HTTPS Sniper could not read, and why. **Import…** brings in a HAR file or requests saved from Burp, and **Save as HAR** writes one, with the sign-ins that Sniper knows hidden. **Replace** changes messages by rule: find and replace, or a [script](docs/guides/http-debugging.md#a-rule-as-a-script) in JavaScript that can sign, decrypt, answer or drop |
| **TCP** | Relays for non-HTTP protocols: TCP or UDP listeners to a target, with TLS decryption and other devices if you allow them, plus CONNECT tunnels that carry no HTTP, decrypted where they are in TLS. Each connection reads as a conversation in Hex or Text, split into messages and searchable; Intercept holds, edits, forwards or drops reads, and Replay resends them ([guide](docs/guides/tcp-relay.md)) |
| **Findings** | Passive checks for sensitive data, source code and files that a server gives out, errors and debug pages of each language, CORS, missing headers, JWT issues, and the management endpoints and backend addresses the Service Map names. One entry per issue per site, host, endpoint or value, and those of one issue on one host are one row that opens; **Rescan** re-checks captured traffic. **Check inputs…** in the menu of a request sends harmless signs in each of its values and lists the values that the server stumbles over, also one that opens a file, redirects to another site, writes a header or is read as a database operator. **Guess parameters…** tries about 1,450 names, or 104 headers, on a GET and lists those that change its answer. **Add finding…** writes down one of your own. **Copy report** writes a finding up with its request, without what signs in |
| **Scan ▸ Recon** | Endpoint discovery per session from a scoped crawler, urlscan and Wayback, with consent per external service and optional limits |
| **Scan ▸ Active scan** | Nuclei community templates: turned-on templates check captured in-scope traffic without sending anything; a manual scan sends the ones you pick to targets you name |
| **Scan ▸ Access** | **Check access…** in the menu of a request sends it, or one request for each endpoint in the list, as your other accounts and signed out, and says who gets the same data. Only GET, HEAD and GraphQL queries go out. **Through a cache** also asks whether a cache gives your page to anybody. **Try ways around…** on a 401 or 403 writes the address in up to 24 other ways and lists only those that get past it. **Try as another site…** tells whether a page of another site can read an answer with your cookies. **Check token…** tells whether the server takes a JWT that nobody signed |
| **Sign-ins** | **Save sign-in…** keeps the cookies and sign-in headers of a request under a name. Replay, Check access, `sniper-cli` and the agent use an account by that name |
| **Known vulnerabilities** | Advisories for detected front-end library versions, from retire.js, CISA KEV and FIRST EPSS files fetched once a day and matched locally: Info findings and Service Map badges, leads to confirm |
| **Replay** | Edit and resend any captured request, override host and port, render the response. Over HTTP/1.x every byte goes out as you wrote it. **Changes** marks what differs from the response before. Related tabs go in groups that fold. **Send at once…**, in the menu beside Send, sends a request up to 50 times so that all arrive at the same moment, or each tab of a group once, and says what a page shows before and after them. **Check change…** there sends a write once as another account or as another site, and says whether its owner is given something else after it. **Also send** in it adds a field that the page shows, such as `role`, and says whether the server took it. **Fields** reads Protobuf (without a schema), MessagePack, CBOR, gRPC and gRPC-Web bodies and edits Protobuf, MessagePack and CBOR request fields. **GraphQL** shows the query of a request with its line breaks, and the variables, and writes an edit back. A body that is not text, such as a file upload, is edited one character per byte, as in Burp's Raw view, and bytes left alone are sent unchanged. Text in a charset that its type names, such as EUC-KR, is edited as text and sent in that charset. **Import cURL** reads `-F` forms |
| **Fuzzer** | Payload lists sent at marked positions (Sniper, Battering ram, or Pitchfork with a list for each position), also inside a binary body such as a file upload, in the background with progress, Stop, a delay between requests and a stop on matching responses. Sort the results by Odd to see first those that answered unlike the others, or select a value in one response and show it for each result in a column |
| **Tools** | Decode, encode, hash, read and sign JWTs, data transformations |
| **Sessions** | Separate workspaces, each with its own records, scope and state, listed beside every tool: one click shows a session, and its row shows where it receives from, held requests and running or finished jobs. A session can capture through a proxy port of its own while the others capture too, with its own browser and TCP listeners. The list groups, pins and sorts sessions, and you choose what a row shows under the name: domains, last capture, created, requests |
| **Scope** | Host and wildcard filters beside the captured hosts and paths, and a switch that keeps requests to any other host from leaving |
| **Map** | A passive Service Map of captured origins, how they relate, and the APIs they serve. **Not called** lists endpoints that captured scripts, forms and OpenAPI documents, a GraphQL schema or an imported API definition name and no request went to; **Get them** loads the scripts that the app names and did not load, and their source maps. Each GraphQL operation has a row of its own |
| **Agent** | Runs your Claude Code, Codex, OMP or OpenCode in a panel beside the session. Tell it what to do: it reads the traffic, sends requests, opens pages in a browser, and uses Scope, Sequence, the Fuzzer and the other screens for you. You allow each change and each send, or let it send inside Scope ([guide](docs/integrations/agent-panel.md)) |
| **Themes** | 12 themes: 7 dark, 5 light |
| **CLI** | `sniper-cli`, JSON-first automation for scripts |
| **AI Skills** | Claude Code and Codex skills built on `sniper-cli` |

### Finding a screen, tab or session

Press **⌘K** (Windows/Linux **Ctrl+K**) and type a part of the name of a
screen, a Replay tab or a session, or of a group. Use ↑/↓ to choose and Enter
to open.

## Screenshots

All captured from Sniper v0.5.6 with synthetic example.com traffic.

### Session

A session's size, requests, findings, scope, pins, rules and scans on one page, with a table of every session on the tab beside it. The gear above the session list opens this screen.

<p align="center">
  <img src="docs/assets/sniper-v0.5.6-session.jpg" width="800" alt="The session page beside the session list: the open session's requests, findings, last capture and size, its scope, busiest hosts, marked requests, manual scan and findings by severity. The list has a pinned session, two groups and Default, and shows which sessions receive on which port" />
</p>

### Replay

Edit a captured request, send it again and read the answer beside it. **Changes** marks what differs from the answer before.

<p align="center">
  <img src="docs/assets/sniper-v0.5.6-replay.jpg" width="800" alt="Replay with two tabs in a group named Orders and a tab that the agent opened: a POST /v1/cart request with another coupon on the left, and on the right its 201 JSON response with the two values that changed marked" />
</p>

### Scan ▸ Active scan

Run Nuclei templates against targets you name; a match opens with the exchange that proved it.

<p align="center">
  <img src="docs/assets/sniper-v0.5.6-scan.jpg" width="800" alt="Scan, Active scan: a finished manual scan of admin.example.com with eight templates and four matches, and the matched /actuator/env request and response" />
</p>

### Scan ▸ Access

Send requests as your other accounts and signed out, and see who gets the same data.

<p align="center">
  <img src="docs/assets/sniper-v0.5.6-access.jpg" width="800" alt="Scan, Access: nine endpoints of Alice checked as Bob and signed out. Bob gets the same data for an order of Alice and its invoice, and both responses are open side by side" />
</p>

### Intercept

Hold a request on its way out, edit it, then forward or drop it.

<p align="center">
  <img src="docs/assets/sniper-v0.5.6-intercept.jpg" width="800" alt="Intercept holding three requests: POST /v1/cart is open with its headers and JSON body for editing, and Drop and Forward buttons" />
</p>

### Fuzzer

Send payload lists at marked positions and compare status, length and timing.
The [Fuzzer quick start (한국어)](docs/guides/fuzzer-assisted-workflow.ko.md)
shows what to paste, how to mark a value and how to preview before sending.

<p align="center">
  <img src="docs/assets/sniper-v0.5.6-fuzzer.jpg" width="800" alt="The Fuzzer with a marked order number and its results sorted by Odd: an answer longer than the others first, then the 404s, with the customer of each order in a column" />
</p>

### Findings

Passive checks and template matches, each with its evidence highlighted. A finding
of the agent can be sent again: **Retest** says whether it is still there
([how](docs/integrations/agent-panel.md#checking-a-finding)).

<p align="center">
  <img src="docs/assets/sniper-v0.5.6-findings.jpg" width="800" alt="Findings with the worst first: an issue found at three places is one row marked ×3, and a finding of the agent is open with “Reproduced 3 of 3” and the matched words highlighted in its response" />
</p>

### Map ▸ Flow

One origin's requests in time order, page load by page load.

<p align="center">
  <img src="docs/assets/sniper-v0.5.6-flow.jpg" width="800" alt="Map, Flow: the client, www.example.com, api.example.com, auth.example.org and static.example.net as lanes, with each page load's requests and redirects drawn in time order" />
</p>

### Tools

A pasted JWT opens the JWT tool: header and claims decoded, the token signed with a key you enter, <code>alg: none</code> variants ready.

<p align="center">
  <img src="docs/assets/sniper-v0.5.6-tools.jpg" width="800" alt="Tools with a JWT pasted in: the decoded header and claims, the token signed with the key entered below, and alg none variants" />
</p>

## CLI and AI agents

`sniper-cli` runs every operation as JSON against the running Sniper. Writes
need `--dry-run` to preview or `--yes` to apply.

```bash
sniper-cli --output compact capture http list --limit 10
sniper-cli capture http replay --id <id> --dry-run
sniper-cli skills install --all --yes
```

The last command installs the `sniper-operator` skill for Claude Code and Codex.
[Using sniper-cli](docs/guides/cli.md) covers PATH setup, the manifest and every
CLI contract.

## Documentation

| Guide | Covers |
| --- | --- |
| [Debugging HTTP with Sniper](docs/guides/http-debugging.md) | Starting Sniper, wired browsers, the UI from another machine, proxy chains, Render, scope and Replay |
| [Using sniper-cli](docs/guides/cli.md) | PATH setup, everyday commands, reads and writes, agent skills, CLI contracts |
| [Service Map](docs/integrations/service-map.md) | The passive map of captured origins, their clients and the APIs they serve |
| [Recon](docs/integrations/recon.md) | Endpoint discovery, consent for external services, limits |
| [Nuclei templates](docs/integrations/nuclei-templates.md) | Passive templates, manual and auto scans, what never runs |
| [Known vulnerabilities](docs/integrations/known-vulnerabilities.md) | The data files, when Sniper fetches them, how versions match, the findings |
| [Sniper in an agent harness](docs/guides/agent-harness.md) | Which part of a harness Sniper is, and what goes in and out |
| [Using Sniper from Claude Code](docs/integrations/claude-code.md) | Installing the skill, checking that it works, what to ask for |
| [Using Sniper from Codex](docs/integrations/codex.md) | The same, for Codex |
| [Agent panel](docs/integrations/agent-panel.md) | Claude Code, Codex, OMP or OpenCode beside a session: what it may send, what leaves your computer |
| [Decoded value preview](docs/decoded-preview.md) | Reading an encoded token without leaving the editor |
| [Architecture](docs/architecture.md) | Why it is built this way, the tech stack, and where each part lives |
| [Contributing](AGENTS.md) | Build, test, and the invariants to not break |

## License

[MIT](LICENSE)
