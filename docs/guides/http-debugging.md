# Debugging HTTP with Sniper

<!-- {% raw %} so that Pages shows two braces as they are -->

**English** · [한국어](../ko/guides/http-debugging.md) · [日本語](../ja/guides/http-debugging.md) · [简体中文](../zh-cn/guides/http-debugging.md) · [Español](../es/guides/http-debugging.md)

Sniper is an intercepting proxy. This guide shows how to see what a client sent
through it, what came back, and what happens when you change a request. The
desktop UI and `sniper-cli` drive the same running process.

For installation see [README.md](../../README.md); for design see
[architecture.md](../architecture.md).

## Starting it

`sniper-desktop` is the app, a window that runs the proxy in-process. `sniper` is
the same server without the window. Both take proxy traffic on `127.0.0.1:8080`.
`sniper` serves the UI and local API on `127.0.0.1:23001`. `sniper-desktop` takes
a free port on each run unless `SNIPER_UI_ADDR` sets one, and shows it as
**UI listener** under **Settings ▸ Runtime**.

Sniper locks its data directory, so a second instance on it exits with
`another Sniper runtime is already using data dir ...`. Try the steps below on a
throwaway instance with its own directory and ports, not on your own session.
Its UI is at `http://127.0.0.1:18901`.

The commands use a release build: run `cargo build --release --bins` in a
checkout first. With an installed copy, write `sniper-cli` for
`./target/release/sniper-cli`, and for `./target/release/sniper` write
`sniper-server` on macOS and `sniper` elsewhere.

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-http \
SNIPER_UI_ADDR=127.0.0.1:18901 \
SNIPER_PROXY_ADDR=127.0.0.1:18902 \
  ./target/release/sniper &

until curl -s -o /dev/null -m 1 http://127.0.0.1:18901/api/runtime; do sleep 0.2; done
```

Send test traffic to a throwaway server, not to someone else's site:

```bash
cat > /tmp/sniper-doc-http-upstream.py <<'PY'
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json

class Upstream(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def respond(self):
        self.rfile.read(int(self.headers.get("content-length") or 0))
        body = json.dumps({"method": self.command, "path": self.path}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = respond

    def log_message(self, *args):
        pass

ThreadingHTTPServer(("127.0.0.1", 18911), Upstream).serve_forever()
PY
python3 /tmp/sniper-doc-http-upstream.py &
```

## Opening the UI from another machine

A UI address other than loopback, such as `192.168.1.10`, or `0.0.0.0` for every
interface, turns on authentication:

```bash
SNIPER_DATA_DIR=/tmp/sniper-headless \
SNIPER_UI_ADDR=192.168.1.10:23001 \
  cargo run --bin sniper
```

Clients on other hosts open the URL with the one-time bootstrap token that Sniper
prints at startup. The UI is plain HTTP, so across an untrusted network use an SSH
tunnel or an authenticated TLS reverse proxy.

## Pointing a client at it

Set the browser's HTTP proxy to `127.0.0.1:8080` in the system network settings
on macOS and Windows, or with a browser proxy extension. For curl, use `-x`:

```bash
unset http_proxy HTTP_PROXY https_proxy HTTPS_PROXY all_proxy ALL_PROXY no_proxy NO_PROXY

curl -s -x http://127.0.0.1:18902 'http://127.0.0.1:18911/api/orders?status=open'
curl -s -x http://127.0.0.1:18902 -X POST http://127.0.0.1:18911/api/orders \
  -H 'content-type: application/json' -d '{"sku":"A-1"}'
```

The `unset` matters: if `no_proxy` covers loopback, curl ignores `-x` and Sniper
captures nothing.

When the proxy listens beyond loopback, a client on another machine is refused
every port Sniper itself listens on: the UI, the proxy, and a wired browser's
DevTools port, at any address of this machine. A hostname on one of those ports
is refused as well, so `http://example.com:8080` fails from that client while
Sniper's proxy is on 8080. Move the proxy to another port to reach such a site.

### Or open a browser that is already wired

Sniper can also open a browser with the proxy and certificate set up: click
**Open browser** in the top bar or in an empty history. Its arrow lists the
installed browsers, marks the default, and has **Make default**; **More
browsers…** shows the others, with a link to install them. Two checkboxes apply
to that opening only: **Let an agent drive it** (`--agent`) and **Throwaway
profile** (`--fresh`), which is deleted when the browser quits.

From the CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser open --browser chrome --agent --yes
```

`capture browser list` shows every browser Sniper knows on this platform,
installed or not. `"default": true` marks the one that opens when you name none,
and `"preferred": true` the saved choice; each is left out when false. A missing
browser has `"installed": false` and an `install_url` to the vendor's download
page (the menu's **Install** link). A missing requirement, such as ego's command
or agent skill, has a `hint` that says where to look. Sniper never installs a
browser or a skill.

`capture browser prefer --browser <name|auto> --yes` saves the default per user,
and `auto` (**Use auto** in the menu) clears it. `--browser` takes `chrome`,
`edge`, `brave`, `chromium`, `ego`, `aside` or `browseros-neo`. With nothing
saved, Sniper opens the first installed of ego, Aside, BrowserOS neo, Chrome,
Edge, Brave and Chromium. If the saved browser was uninstalled, it falls back to
that order and says so in `warnings`.

A browser opened for a session other than the active one has a profile of its
own, so it starts signed out. **Share sign-ins** in the **Open browser** menu
(`capture browser share-sign-ins --enabled true --yes`) makes a browser start
with the cookies of all of Sniper's browsers of the same kind, so signing in
once, in any of them, serves the next one opened. Where two hold the same
cookie, it takes the one updated last. On Windows, and on Linux without the
`sqlite3` command, it takes only the cookies of the browser that saved its own
last. Unlike the two checkboxes, the switch is saved. The copy is made when the
browser starts, from the cookies on disk, which Chromium writes about every 30
seconds; a sign-in made later stays in its own window, and local storage is not
copied. It is off by default: testing as two users needs the browsers apart.
The result of `capture browser open` names the colour the window wears
(`color`, `color_name`), and `session port list` gives each session's
(`browser_color`, `browser_color_name`). ego lite 0.6.5 and later do not show
the colour on the window; an agent driving ego names its task space after the
session instead.

| Browser | Platforms | An agent drives it through |
|---|---|---|
| Chrome, Edge, Brave, Chromium | macOS, Windows, Linux | the DevTools protocol (Playwright, chrome-devtools-mcp) |
| [ego](https://lite.ego.app/) | macOS | ego's own CLI and agent skill |
| [Aside](https://aside.com/) | macOS, Windows | Aside's CLI REPL |
| [BrowserOS neo](https://docs.browseros.com/neo/install) | macOS, Windows | its MCP server |

`capture browser open` starts a process, so it needs `--yes`, or `--dry-run` to
see the request first. The result says how to reach the browser:

```json
{"browser":"chrome","driver":"cdp","control":{"driver":"cdp","endpoint":"http://127.0.0.1:53469"},
 "fresh":false,"pid":39189,"profile_dir":"…/browser-profiles/chrome",
 "proxy":"127.0.0.1:18902","url":"about:blank"}
```

The browser gets:

- The proxy and Sniper's root CA for that browser process, with nothing added to
  the operating system or any certificate store.
- Loopback through the proxy, so a local app appears in the history. Chromium
  sends `localhost` and `127.0.0.1` direct by default.
- Its own profile, apart from your everyday one. `--fresh` uses a throwaway
  profile that is deleted when the browser quits. On macOS, closing the last
  window does not quit it.
- A DevTools port, only with `--agent`. The port lets any local process drive a
  browser that holds your logins. For BrowserOS neo, `--agent` turns on its own
  server instead. ego and Aside have no port, and their `control` is always
  returned.

#### Keep logins between launches

Each browser keeps one profile at `<SNIPER_DATA_DIR>/browser-profiles/<browser>`.
Sign in once in the window Sniper opened. Later launches reuse that login if you
keep the same data directory and do not use `--fresh`. Sniper copies logins from
its other profiles only while **Share sign-ins** is on. If a site keeps asking you to sign in, compare the
profile path in `chrome://version` between launches.

For a one-off clean test, use `--fresh`; the saved profile stays as it is. To
clear saved logins, clear site data in the browser Sniper opened; Sniper has no
reset of its own. Do not clear site data or Aside's password vault to
troubleshoot a repeated sign-in prompt.

Aside and ego have accounts and first-run screens of their own:

- Sniper does not skip Aside's account screen. Aside supports local profiles
  without an account ([changelog](https://docs.aside.com/changelog/native),
  v1.0.728.1), but [its own AI models](https://docs.aside.com/help/ai) need one.
  If onboarding comes back after a restart, check the version: v1.0.922.1 fixed
  that. The `aside` CLI signs in separately (`aside account status`), and Sniper
  does not touch its credentials.
- Finish ego's first-run onboarding before you use the agent workflow. It
  registers the `ego-browser` command
  ([quick start](https://lite.ego.app/document/en/docs/quick-start)). Sniper does
  not create ego Spaces. An agent that creates one with ego's
  [native API](https://github.com/citrolabs/ego-lite/blob/main/docs/native-bindings-api.md)
  should address it by numeric ID, since names can repeat. A completed Space
  belongs to the user; do not claim it automatically.

#### How each one is driven

The browser decides the `driver`, and the result's `control` says how to reach it:

| | `chrome`, `edge`, `brave`, `chromium` | `ego` | `aside` | `browseros-neo` |
|---|---|---|---|---|
| `driver` | `cdp` | `ego-cli` | `aside-cli` | `browseros-mcp` |
| `control` | `{"driver":"cdp","endpoint":"http://127.0.0.1:<port>"}` | `{"driver":"ego-cli","server_name":"…","command":"ego-browser --ego-server-name=… nodejs -e '<script>'"}` | `{"driver":"aside-cli","command":"aside repl '<code>'"}` | `{"driver":"browseros-mcp","endpoint":"http://127.0.0.1:<port>/mcp"}`, with `--agent` |
| Agent actions | a CDP client you bring | built in | built in, through its REPL | built in, through MCP |
| Snapshot with `@ref`s, handoff to the user, visible cursor | no | yes | not documented | not documented |
| Platforms | macOS, Windows, Linux | macOS | macOS, Windows | macOS, Windows |
| Needs on this machine | nothing | ego lite, its command, and its agent skill | Aside and its `aside` command | BrowserOS neo |

An agent that opens a browser without naming one should read `driver` and
`control` from the result, not assume a DevTools endpoint.

For `cdp`, connect any CDP client to `control.endpoint`, such as Playwright's
`connectOverCDP` or chrome-devtools-mcp with `--browserUrl`. Sniper bundles none.

For `ego-cli`, use ego's own agent skill, and pass the server name from `control`
on every `ego-browser` command:

```bash
ego-browser --ego-server-name=sniper-18902-3f2a9c1d nodejs -e '
const task = await taskSpace("check the menu");
const page = task.page("p1");
await page.goto("https://example.com/", { timeout: 40000 });
console.log(String(await page.snapshot()));
' 2>&1
```

- Without the server name you drive your everyday ego, with your own profile and
  no proxy, so nothing is captured. ego's skill does not mention this flag.
- `console.log` inside `ego-browser nodejs` writes to stderr and leaves stdout
  empty. Read it with `2>&1`; a readiness check with `2>/dev/null` never
  succeeds.
- Click as a person does: take a snapshot, pick an element by its `@ref` or a
  `loc=` locator, `page.click` it, then `waitForURL` or take a new snapshot.
  `page.goto` skips what the site's script does on a click and sends a different
  request.

For `aside-cli`, drive Aside through `aside repl '<code>'` with deterministic
steps, not through its own assistant (`aside "<task>"`, `aside exec`). The
`aside` command drives whichever Aside is running, so quit any other Aside first
or nothing is captured. Sniper sends Aside's shared daemon (`127.0.0.1:21420`)
direct, which keeps its account and password-manager traffic out of the history.
On a profile's first launch Aside does not show the requested page; opening
again shows it.

For `browseros-mcp`, open with `--agent` and connect an MCP client (Streamable
HTTP) to `control.endpoint`. Without `--agent` the server stays off. With it, the
browser also listens on every network interface (ports 9010 and 9011 by
default). The browser always opens a DevTools port on loopback (9110 by default),
which Sniper cannot turn off. Calls from its pages to the server stay out of the
history. A `--fresh` profile may return a warning instead of `control`: its
bundled server cannot open the shared `~/.browserclaw` database once a newer
server has updated it. Use the persistent profile, which keeps the newer server.

#### Opening again, limits and warnings

- Opening again while a browser runs on the same profile opens another window in
  it (`"reused": true`).
- If the running browser was started for a different proxy, or without the
  DevTools port you now ask for, the open is refused and says which. Quit the
  browser fully and open it again (with `--agent` if you need the port), or open
  a separate one with `--agent --fresh`.
- Different browsers run side by side. Up to eight `--fresh` browsers can be open
  at once.
- A DevTools port is refused while the proxy listens beyond loopback, because
  such a proxy relays requests to local ports. The check runs only when a browser
  opens, so quit any browser with a DevTools port before you rebind the proxy
  beyond loopback.
- A browser that fails to start or exits at once is reported in `warnings` (a
  toast in the UI) with the end of its output. A persistent profile keeps the
  full output in `sniper-launch.log`.
- A new browser also talks to its vendor (updates, its own sign-in state),
  mostly on a new profile's first launch. Sniper starts it without most of that,
  and the HTTP list hides the rest: untick **Hide browser requests** under
  **Filter** to see it. Such a request says in its headers that no page made it.
  Over plain HTTP a browser leaves those headers out, so a few still show. One to
  a host that your Scope names always shows, and so does one of an Electron app.
- To read what the app did without what Sniper tried, untick **Show requests
  sent by checks** there. The list then leaves out what the checks, the Fuzzer
  and Active Scan sent.

## Sending traffic through another proxy

In **Capture → Settings**, turn on **Proxy chain** and enter the upstream proxy,
such as `http://127.0.0.1:8081` or `socks5h://127.0.0.1:1080`, with an optional
username and password. Captured traffic, Replay, Fuzzer and Sequence then go
through it. If it fails, requests fail; Sniper does not fall back to a direct
connection. Hosts under **Connect directly to** (scope patterns such as
`*.example.com`) skip it.

Settings are per session, and the password is stored in the session files on
disk. `sniper-cli capture proxy` reads the settings, and
`sniper-cli capture proxy --stdin --yes` replaces them from JSON with `enabled`,
`url`, `username`, `password` and an optional `bypass_hosts` array.

## Connecting a host to another server

To test a staging server or the origin behind a CDN under the name of the site,
add the host under **Connect elsewhere** in **Capture → Settings**: a host as in
Scope, such as `app.example.com` or `*.example.com`, and the server to connect to,
such as `192.0.2.10` or `staging.example.com:8443`. Without a port, the one that
was asked for stays. The first entry for a host counts, and the server it names
is not looked for in the list again.

Only the connection changes, for all that the session sends. `Host`, the name in
TLS and the certificate check stay those of the host, and so does the row in HTTP,
which has a note such as `Connected to 192.0.2.10:8443`, as have a WebSocket tab of
Replay and a Recon job. Scope is about the host too. A proxy chain is asked for a
tunnel to the new server, for plain HTTP as well, and **Connect directly to** is
compared with it. TCP listeners keep the target they have.

```bash
sniper-cli capture connect-elsewhere set --entry app.example.com=192.0.2.10 --yes
sniper-cli capture connect-elsewhere get
```

`set` replaces the list, `--entry` can be repeated, and `--clear` empties it.

## Watching requests arrive

In the UI, the **Capture** tab's **HTTP** sub-tab shows recorded traffic that
matches the current filters. The **Capture** switch is on while requests are
recorded. The word beside it says what else can be the case:

- **Paused**: HTTP capture is disabled; traffic still passes through.
- **Capture unconfirmed**: Sniper could not confirm the outcome of an explicit
  Capture change, so recording may be on or off. The tooltip shows the last
  confirmed state and what another click will request. Sniper does not retry the
  change automatically.

From the CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http list --limit 10
```

The result is a JSON array. In short, the two requests above are:

```
#2 POST   http://127.0.0.1:18911/api/orders -> 200 (3 ms)
#1 GET    http://127.0.0.1:18911/api/orders?status=open -> 200 (8 ms)
```

`capture http list` also takes `--host`, `--method`, `--status`,
`--status-range`, `--mime`, `--since`, `--hide-browser-requests`,
`--hide-sent-by-checks` and `--query`, plus `--page` for pagination metadata. `--query` matches request metadata only: method, host,
path, status and MIME type. To find a value in headers or bodies, search:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

Matches are grouped by transaction, each with its `side`, `offset` and
`context`. An empty result means the value is absent only when `complete` is
`true`. Otherwise `stopped_by` says whether `--max-matches` or `--byte-budget`
ran out; the newest transactions are searched first. `unsearchable` counts the
transactions whose bodies could not be read, and `partly_searched` those with a
body that was cut at the capture limit, is still compressed or still open. The `url` side is
the whole URL, with scheme and host.

In the UI, select a value of 4 to 200 characters in a request or a response and
choose **Find "…"** from the right-click menu. It lists every request that has the
value, bodies included, among those your filters let through. **First in #4**
beside the count goes to the oldest of them, which tells you where the value came
from. A body that was cut or could not be read is not searched, and the button's tooltip
says so. When there are too many matches, the button is missing.

## Bringing in a file

**⋯ ▸ Import…** in HTTP takes the requests of a HAR file or of Burp's **Save
items** (XML), up to 64 MiB. Each becomes a row with its own time and the note
`Imported`, and Findings, Map and search work on it as on a captured one. An entry
without a response is a row without one, and one that cannot be read is counted in
the message. Nothing is sent. From the CLI, with `--dry-run` to see what would
come in:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 capture http import traffic.har --yes
```

The messages of a WebSocket in a HAR file and the names of time zones that only Java
knows are not read: such a time is taken for that of this computer.

**Import…** also takes an API definition: OpenAPI 3, Swagger 2.0 or a Postman
collection, as JSON or YAML. Its endpoints come into **Map ▸ APIs ▸ Not called**
([Service map](../integrations/service-map.md#api-lists-and-parameters)). When the
file does not say at which host the API is, Sniper asks for the base address
(`--base` in the CLI). It takes a GraphQL schema too, the JSON that answers an
introspection, and asks for the address of its GraphQL.

## Saving requests as a HAR file

**Copy or save ▸ Save as HAR** in the menu of a request writes that request with
its answer to a HAR 1.2 file, and **⋯ ▸ Save list as HAR** all that the list shows.
What Sniper knows for a sign-in is replaced with `[hidden]`, as in a copied report:
read the file before you give it to somebody. A body in which it cannot look for one
is left out, and the file says so: one that is neither text nor a picture, sound or
font, one over 5 MB, and one that a report shows nothing of. **Save as HAR with
sign-ins** has everything as it was captured. CONNECT tunnels and the messages of a
WebSocket are in neither. From the CLI, by the numbers in HTTP or by the filters of
`capture http list`:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 \
  capture http export --host api.example.com --status-range 5xx --out errors.har
```

## Reading one transaction

Click a row in the UI to open the detail panel. From the CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

The number of its row in HTTP does in place of the ID, here and in the commands
below.

The result has `method`, `scheme`, `host`, `path`, `status`, `duration_ms`, and
`request` and `response` objects. Each holds `headers`, `body_preview`,
`body_size`, `body_encoding`, `content_type` and `preview_truncated`.

In the UI, **Inspector** at the right edge lists the values of the query, a form and the
cookies, and the headers. Below a value that is Base64 of JSON or of plain text, a JWT
among them, it says what the value has in it. A value that is only perhaps Base64 has no
such text.

A gzip body with several members is decoded as a whole. A response that is
damaged or ends early is decoded as far as it goes, and a note says so. Over
16 MiB of text a response keeps its encoded bytes; while it is open, or if it
was cut off, you see the start of its text. A damaged request keeps its encoded
bytes. `body_size` stays the wire size; a decoded body adds `decoded_body_size`
and `content_decoded`. What a version before 0.3.3 captured keeps its preview;
capture the traffic again to see the rest.

## Reading the original source

A source map with the app's own code in it, or a script with such a map inside, has a
**Sources** tab beside Pretty and Raw in HTTP and in Replay. It lists the files of the app and
shows the one you choose; libraries are behind a switch. `↑` and `↓` go through the list, and the search under
the pane looks in the file that is open. Of a body over 10 MB, Pretty, Raw and Hex show the first
10 MB. From the CLI, `--sources` lists the files, and `--source` prints one:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --sources
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --source src/api/orders.ts
```

A browser asks for a source map only while its developer tools are open. **Map ▸ APIs ▸ Not
called ▸ Get them**, or `scope service-map get-scripts`, gets those of the captured scripts.

## Comparing two responses

To see what differs between the responses of two transactions, name the earlier
one first:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http compare <transaction-id> <other-transaction-id>
```

`changes` lists the status, the headers by name, and the body: by field when both
are JSON (`orders[2].owner`), by word when they are text, and by size when they
are bytes. The headers that came after the body, such as `grpc-status`, are in it
as `trailer`. `old` or `new` is absent when a value came or went. `real` counts the
changes. A value that changes by itself, such as a moment, a UUID, a nonce, a
long random value or a `Date` header, is in the list with `"noise": true` and is not counted.
`stopped` says why there may be more: `cut_body`, `long_body` or `many_changes`.

## Rendering a response

The **Render** tab in HTTP history, Replay and the Fuzzer's results draws HTML
and images in a sandboxed frame, with scripts, forms, links and network access
off. **Settings ▸ Display ▸ Load images, styles and fonts in Render** lets it fetch
the images, stylesheets and fonts a page names, through Sniper and the proxy
chain. Those requests go to the target and any other host the page names, but not to
your OAST server, and HTTP history does not record them. Scripts never run.

## Findings in the history

With **⋯ ▸ Mark findings** on in HTTP (or **Mark in HTTP** in Findings), requests with a
finding get a severity badge in Notes, a row tint (Settings ▸ Display) that the
colour filter can gather, and the highlighted evidence. A note or colour tag you
set takes precedence.

In the Findings list, one issue on one host is one row, however many paths it was
found on: `×42` says how many. Press the count, or `→` on the selected row, to
open them below it, and `←` to close it. The most severe one stands for the row,
of those the newest. What the agent or you added is never put together.

[The passive scanner](../integrations/passive-scanner.md) says what is listed, such as
source code, settings with a password, and files of the system that a server gave out.

**Error messages** is what a server says when it fails. How grave one is follows from
what can be done with it:

| Severity | What was in the response |
| --- | --- |
| High | a console that runs code (Werkzeug, Rails, Struts in development mode), or a page with the requests of other visitors (`trace.axd`, ELMAH, the Symfony profiler) |
| Medium | the page of a framework with the source around the error, a toolbar for developers, a server for development (Vite, webpack, Next.js), a stack trace, or an error of a database or a template engine |
| Low | an error message with a path of the server in it |

An error that says it could not open a file which the request names is Medium, and the
finding names the parameter. An article, an issue or an assistant that only shows such a
text gets no finding, and neither does a page that gives back what the request sent.

**Hide**, or `Delete`, takes a finding that means nothing here out of the list, the
count and the marks in HTTP; on a closed row, all of them. **Rescan** does not bring
it back. **⋯ ▸ Hidden** lists the hidden ones, with **Show again**. **Clear
findings** forgets them, and what you changed in a finding.

**Edit…**, in the menu of a row and under **⋯** beside its detail, changes the severity
of a finding and adds a note. The text of the rule stays above the note, with the
severity it gave. A finding that you or the agent added gets another title and text in
the same way. The list, the marks in HTTP and the report go by the change, and
**Rescan** keeps it. Once the rule or a check gives the finding another severity, that
one shows, and your note stays. In a terminal: `sniper-cli findings edit --id
<finding-uuid> --severity low --note "Only staff can reach this page." --yes`.

**Copy report**, in the menu of a row, writes the finding up in Markdown for a bug
bounty program: what is wrong, the request to send, the part of the response that
shows it, and what the last retest said. Where the finding has a control request, the
report says what that got and who sent each: "What is normal: `GET /orders/1042` as omar
gets 404." On a closed row it takes all of them, up to 100. Values whose name says that they sign in are replaced with `[hidden]`, and so is the
code of a link that has `reset`, `verify`, `activate`, `confirm` or `password` before it in
the path, also in `Referer` and `Location`. A code that does not look random is shown, and
so is that of another link. What is hidden in the request and the response is hidden in
the title and the text of the finding too, from 8 characters on. Where Findings lists a
file, a secret, source code, an error, a comment or a password form in that response, the
report leaves the body out, as it can have more passwords, and names the line where the
rule knows it. Read the rest before you send it to somebody.

**Add finding…**, in the menu of a request in HTTP or in Replay, writes down one of
your own.

### A finding that needs several requests

Some bugs need requests before the one that shows them: put a thing in the cart, then
change its price. Send them as a sequence, then right-click the step in **Results**, or a
marked text of its response in HTTP, and choose **Add finding…**. The finding has all the
requests up to that step. **Shown by** takes a text of the response, and starts with what
you marked.

With that text the finding has **Retest**. It runs the sequence as it is saved now, up to
that step, and sends each request once. Where one of them can change something, such as a
POST, it lists them and asks first, and asks again if the sequence is saved anew meanwhile.

| It says | It means |
| --- | --- |
| Still there | The response of the step has the text. What an earlier run changed on the server can show it in a repaired app too, so undo that first |
| Not shown now (403) | It does not. Nothing was compared with it, so look at the response before you call it repaired |
| Signed out | The server answered as for nobody |

**Retest** can also end without an answer. It then says why, and the last result stays:

- a request before that step fails, or gets another status than when you added the finding;
- the server is down or busy;
- the text is missing, and a request before that step is no longer in the sequence.

Nothing goes out where the sequence or the step is deleted, or the step has another method
or host by now. Press the line with the result to open the sequence.

**Copy report** has the requests as numbered steps, each with its status and the names of
the values that a later one takes from its answer. A value whose name in the sequence says
that it signs in, such as `token`, is hidden too.

## Trusting the CA, and what that means

Sniper reads HTTPS by terminating TLS. It creates one root CA on first run,
keeps it in the data directory, and signs a certificate for each host as traffic
arrives. Get the root from the proxy's built-in host, `sniper`:

```bash
curl -s -x http://127.0.0.1:18902 http://sniper/cert/root.pem -o /tmp/sniper-doc-root-ca.pem
openssl x509 -in /tmp/sniper-doc-root-ca.pem -noout -subject -issuer -dates
```

In a proxied browser, `http://sniper` (or `https://sniper`) has **Download PEM**
and **Download DER** buttons. DER is also at `http://sniper/cert/root.der` and at
`/api/certificates/root.der` on the local API. In the desktop UI,
**Settings ▸ Runtime ▸ Certificate authority ▸ Open folder** opens the folder that holds the files.

A machine that trusts the root accepts a certificate for *any* host from whoever
holds the private key, and the key sits unencrypted in your data directory.
Trust it on the machine you test with, and remove it when you are done.

A client that does not trust the root fails; curl reports
`SSL certificate problem: self signed certificate in certificate chain`.
`--cacert /tmp/sniper-doc-root-ca.pem` trusts the root for one curl command.
Decrypted HTTPS requests appear in the history like any other, next to a
`CONNECT` row for the tunnel.

## Only what one click sends

Press **⌘E** (Windows/Linux **Ctrl+E**) in HTTP history, or tick **New from
now** under **Filter**, then click. The list shows only requests that started
after that moment, beside **Since 21:40**; press again to start anew, and Esc or
its × to end it. Each session keeps its own until the window closes. From the
CLI, `capture http list --since` takes `30s`, `1h`, or a time with its zone, such
as `2026-12-30T21:40:00+09:00`.

## Filtering by scope

In the UI, the **Scope** tab shows an include list and an exclude list beside the
captured hosts and paths. **Add host to Scope**, in the menu of a request, adds its host to
the saved include list, and is there only for a host that neither list covers. The
**In scope** pill above the HTTP history filters the table to scope. From the CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --dry-run
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact scope get-scope
```

Every write command takes `--dry-run`: it prints the API call it would make,
marks the output `"dry_run":true`, and changes nothing. `--yes` applies it.

Scope matches hosts only:

- `*.example.com` matches the domain and everything under it.
- `log-*.example.com` is a glob.
- `api.example.com` is exact.
- A port or path in a pattern is dropped: `127.0.0.1:18911/api/*` is stored as
  `127.0.0.1`, and covers every port and path of it. The field says so below, and
  `set-scope` in `note`.
- A name that is not ASCII is stored in the form a browser sends:
  `bücher.example.com` as `xn--bcher-kva.example.com`.
- One entry can hold several hosts, with commas or spaces between them.
- An entry that names no host is refused, and so is a network such as
  `192.0.2.0/24`. Nothing is saved then.

The API takes the scoped view as `in_scope_only`, but `capture http list` has no
such flag; filter with `--host` instead.

## Changing messages with Replace rules

**Capture ▸ Replace** has the rules that change messages on their way. A rule finds
a text or a regex in one part of the request or of the response, and puts another
in its place. **Host and path** narrows it to some addresses, and **Note and color**
marks the rows that it changed. **Test** runs the rule as it stands in the editor,
saved or not, on the request selected in HTTP, or else on the newest one that it is
for, and shows what it changes. It sends nothing and adds no row.

### Where a rule is used

**Used in** has a tick for each of four places. A new rule has all of them.

| Tick | Whose requests |
| --- | --- |
| **Proxy** | What browsers, apps and other clients send through the proxy |
| **Replay** | Replay, Send at once, Sequence and the agent |
| **Fuzzer** | The Fuzzer |
| **Checks** | Check access and the other checks, Retest, Active Scan and Get scripts |

A check judges what comes back. With **Checks** ticked, it judges a response that
your rule changed: where a script turns a 403 into a 200, Check access says that the
other account gets the data. So **Checks** is off when a rule becomes a script.
Tick it for a rule without which the server takes no request, such as a signature.

### A rule as a script

Choose **Script** as the **Target** to write the rule in JavaScript. It has one or
both of two functions, and **Examples** has five to start from. This one signs each
request:

```js
const key = "my-key";

function onRequest(request) {
  request.headers["X-Timestamp"] = String(Date.now());
  request.headers["X-Signature"] = hmacSha256(key, request.method + request.path + request.body);
}
```

And this one takes the token of a sign-in over to the requests after it:

```js
let token = null;

function onResponse(response, request) {
  if (request.path === "/login") token = JSON.parse(response.body).access_token;
}

function onRequest(request) {
  if (token) request.headers["Authorization"] = "Bearer " + token;
}
```

| | What a script has |
| --- | --- |
| `request` | `method`, `path` with its query, `headers`, `body` as text and `bytes`, to read and to write. `scheme`, `host` and `port` only to read: no rule moves a request to another server. In `onResponse` it is the request that was sent, only to read |
| `response` | `status`, `headers`, `body` and `bytes`, to read and to write. A compressed body is opened first |
| `headers` | `headers["x-sign"]` whatever its case, `null` where there is none. `delete headers["x-sign"]`, `headers.add(name, value)`, `headers.all(name)`, and `for (const [name, value] of headers)` |
| `return reply({ status, headers, body })` | In `onRequest`: Sniper answers, and sends nothing |
| `return drop()` | In `onRequest`: nothing is sent, and the client gets a 403 from Sniper, as with **Drop** in Intercept. In Replay, an error names the rule |
| `md5` `sha1` `sha256` `sha512` | `sha256(data)` in hex, or `sha256(data, "base64")` and `"bytes"` |
| `hmacSha1` `hmacSha256` `hmacSha512` | `hmacSha256(key, data)`, with the same third value |
| `aesEncrypt` `aesDecrypt` | `aesEncrypt({ mode: "cbc", key, iv, data, as: "base64" })`, with `ecb` and `gcm` too. GCM has its tag at the end of the data |
| `base64Encode` `base64UrlEncode` `hexEncode` | And their `…Decode`, which give bytes: `toText(base64Decode(text))`. `atob` and `btoa` are there too |
| `toBytes` `toText` `URLSearchParams` `uuid()` | As their names say |
| `console.log` | Shown by **Test**, and in the notes of the row |

Data and keys are a text or bytes (`Uint8Array`). Variables outside the functions
keep their values from one message to the next, until you save other code or close
the session.

When a script fails, the message goes on as it was, and the row says why and in
which line. The same is true where a script does not get to run. Its limits:

- A call has 1 second and 64 MB. A message that has to wait more than 5 seconds
  for earlier calls goes on without the script.
- A body can have 16 MB, and a response has to end: one without a length that is not
  over after 10 seconds goes on without the script, as do server-sent events.
  WebSocket and gRPC are left out.
- A session can have 20 scripts that are on, each with up to 256 KB of code.
- There are no files, no network, no timers and no imports.
- In the Fuzzer, the checks and Send at once, `reply` and `drop` are an error of that
  request, not an answer of the server.

## Replaying a request with a change

In the UI, right-click a history row, choose **Send to Replay** (⌘R), edit the raw
request in the Replay tab, and press **Send**. From the second send on, **Changes**
over the response marks what differs from the response before it; its menu
compares with the first one. The CLI takes the same three steps:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay open --transaction-id <transaction-id> --yes

printf 'GET /api/orders?status=closed HTTP/1.1\r\nhost: 127.0.0.1:18911\r\naccept: */*\r\n\r\n' \
  > /tmp/sniper-doc-http-replay.txt
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay update --tab-id <tab-id> --request-file /tmp/sniper-doc-http-replay.txt --yes

./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay send --tab-id <tab-id> --yes
```

`replay open` returns the tab with its `id` and the target it took from the
capture, and the UI shows the same tab. Each send adds a new row to the history.

A body that is not text, such as a file in a multipart upload, shows one
character per byte in Replay and Intercept, as Burp's Raw view shows it. Change
`filename="a.png"` in place, and every byte you leave alone is sent as it was.
**Import cURL**, in Replay while it has no tab and in the menu of the request, reads `-F`
forms. It does not read local files, so a part given as `@file` or `<file` stays empty.

Text in a charset that `Content-Type` names, such as `text/plain; charset=euc-kr`,
shows as text in Replay, Intercept, the Fuzzer and Sequence, and is sent in that
charset. A character that the charset does not have is sent as UTF-8, and a
message names it. A Fuzzer payload goes into such a body as UTF-8.

`--host`, `--port` and `--scheme` on `replay open` and `replay update` change
where the request goes without touching its `Host:` header. With `--host`, as
with a server in the fields of a Replay tab, the request may have no `Host:`, an
empty one, or one that names no server. So may one for `fuzzer set-template`
and the Fuzzer.

A request read with `--request-file` or `--stdin` has no scheme of its own.
`--scheme`, or the scheme of a URL given to `--host`, sets it and is not an
override. Without either it goes over HTTPS, whatever the port, so give
`--scheme http` for a local server over plain HTTP.

`--label` on `replay open` and `replay update` names the tab, so an agent sending
several requests can mark what each one tests:
`replay update --tab-id <tab-id> --label "closed orders" --yes`. `--label ""`
clears the name. A label-only update also works on a saved WebSocket tab and
sends no request. Labels collapse whitespace and are limited to 80 characters.
`--label` with request or target options needs an HTTP tab.

`--group` on the same commands puts the tab in the group of that name, and a new
name starts one: `replay open --request-file login.txt --group "login" --yes`.
`--group ""` takes the tab out. It needs an HTTP tab. In the app, right-click a
tab to move it to a group, or drag it in, and click the group's name to fold it.
Cmd-click (Ctrl-click on Windows and Linux) or Shift-click selects several tabs
to move together.

### Another Host

To see what a server does with a `Host` that is not its own, change the header:
in Replay, the Fuzzer or Sequence, in a request that Intercept holds, or with a
Replace rule. The request still goes to its server, with the server's name in TLS,
and only `Host` is new. HTTP/2 calls it `:authority`. HTTP lists the request under
the server, and its details show the `Host` that went out. A rule that adds a second
`Host` sends both; over HTTP/2 only the first goes out, and the row says so.

An IP address as the target is different over HTTPS: TLS then asks for the name in
`Host`, which is how to ask the server behind a CDN for a site. A WebSocket tab asks
in the same way.

A WebSocket tab sends its **Handshake headers** as you wrote them, each with a space
after the colon. Sniper reads no compressed frames, so it leaves out
`Sec-WebSocket-Extensions`, and it adds the headers that make an upgrade, such as
`Sec-WebSocket-Key`, where they are missing. The tab says below the headers what it
changed.

### Requests at the same moment

A coupon that can be redeemed once may be redeemed twice when two requests meet
between the check and the write. **Send at once…**, in the menu beside **Send**,
sends the request of the tab 2 to 50 times, 20 unless you say otherwise. The same
item in the menu of a tab group sends each of its tabs once. From the CLI:

```bash
sniper-cli replay at-once --tab-id <tab-id> --count 20 --dry-run
sniper-cli replay at-once --tab-id <tab-id> --count 20 --look 118 --yes
sniper-cli replay at-once --group "checkout" --dry-run
```

Sniper holds back the end of each request until all the others are there, then
lets the ends go: over HTTP/2 the last frames in one write on one connection,
over HTTP/1.1 the last byte of each connection. A server that takes fewer HTTP/2
requests at a time gets no more than that, and the result says so. The answers
are counted by kind, such as `18 × 200, 2 × 409`; press one to open a row of it
in HTTP. An end that waits 10 seconds goes without the others.

The answers do not tell a race: twenty 200s are right for a like that counts once.
**Look at** is a GET that shows what the requests do, such as the balance, or a query
of GraphQL. It has to be captured with a cookie or another sign-in and a 2xx answer.
It goes out twice before them and once two seconds after, and the result
says what it shows: `10 of 10 gave 200. balance: 100 → -500.` What differs
between the first two looks is left out, but for a number: `stock: 497 → 96, by itself
-1 each time`. A page that came from a cache is **Unclear**. Sniper gives no
verdict, as it does not know how often is right. Chosen by itself is the newest GET of
the same path, or of the path above, from the account that sends the requests. With
**None** they go out alone. When the first look fails, none of them goes out.
`--dry-run` lists what can be looked at.

### Sending as another user

Sign in as user B in a browser of its own session, right-click one of those
requests in HTTP history and choose **Save sign-in…**. The cookie and the sign-in
headers of that request get a name, for the host it went to. Save the name again
from a request to another host to add that host. A name belongs to the session it
was saved from, and every session can use it.

In Replay, right-click the request in Pretty or Raw. **Sign in as** lists the names
saved for its host, and **Signed out** takes the cookie and the sign-in headers off. A
WebSocket tab has them in the menu beside **Connect**, for its handshake.
When `user B looks signed out` stands above a response, sign in again in that
session's browser and press **Update**. Sniper puts a sign-in only on a request to a host it
was saved for. The values are in the session's folder and go with the session.

A sign-in with a token that names its account (a JWT) follows that session's browser by
itself: when the browser gets a new token, the next request that Sniper signs in has it,
also halfway through a Fuzzer attack or a check. Any other sign-in, and a value you typed
over, stays as it is until you change it.

A check of an older GET or HEAD goes out with the newest token of the same account, and
the dialog names the sign-in. HTTP has to have the answer that gave the old token.
**Retest** takes the newest one too, once the token of the finding has ended and if its
control had that same token: the result then says `with a newer token`. All else goes out as
it was captured: a request that writes or signs out, a token that somebody made to try it, a
finding about a token, and a request that has its token in the address too. Where a check ends signed out and HTTP
has a newer sign-in that Sniper cannot tell for the same account, it names the request:
look whose it is, then **Update**.

Tokens with a value that is new each time, as those of Entra ID and Keycloak, do not tell
that they are of one account. An older request with one goes out as it was captured, and
nothing names a newer one: send it with the sign-in, then check that request.

```bash
sniper-cli sign-in save --request <id> --name "user B" --session-id <session-id> --yes
sniper-cli replay open --transaction-id <transaction-id> --sign-in "user B" --yes
```

`capture http replay`, `replay open`, `replay update` and `fuzzer set-template`
take `--sign-in <name>` or `--signed-out`. `sign-in list` shows names, hosts and
the names of the headers, never the values.

### Telling GraphQL requests apart

A GraphQL service answers everything at one path, so HTTP history names the operation
behind it: `/graphql · query GetOrder`, or `/graphql · query GetOrder +3` for a batch
with three more. The search field finds the name, and **Map ▸ APIs** has a row for each
operation. One without a name is told by its fields, such as `query {order, me}`.
Requests that an earlier version captured have no name.

### Checking who else gets the same

**Check access** finds endpoints that give one user's data to another account, or to
somebody signed out. Walk through a service as one user, then right-click a request in
HTTP history and choose **Check ▸ Check access…**, for it alone or for all that is shown.
The sign-ins saved for its hosts and **Signed out** are ticked: take out who should not be
asked. The dialog counts what goes out on **Check**.

It sends GET, HEAD and GraphQL queries to hosts in Scope, for at most 2,000 endpoints: the
newest request of each with a 2xx, twice as its owner and once for each choice. It leaves
out:

- a GraphQL mutation, a path that signs out, and a URL with a key or a one-time code;
- a static file, a WebSocket, a request without a sign-in, a POST of GraphQL with only a
  hash of its query, and what Sniper itself tried without a 2xx.

**Scan ▸ Access** has a column for each account:

| Verdict | The answer |
| --- | --- |
| **Same** | The owner's data: the same status, and nothing different that counts |
| **Different** | A 2xx with other data, such as `/me` gives |
| **Refused** | 401, 403, 404, 405, a sign-in page, or a GraphQL error without data |
| **Unclear** | Anything else: no answer, one cut off, or one with nothing in it |

What differs between the owner's own two answers does not count. Press a cell to see both
responses with the changes marked: `←` and `→` go on to the next account, `↑` and `↓` to
the next row.

A row stands out when an account gets **Same**, unless somebody signed out is given the
data too. It is a lead: the data may be meant for every user. Where signed out gets
**Same** too, or nearly the same, the page is public. Where
**Owner** has no name, look at whose data it is: it can be of an account that you ticked.
When the owner looks signed out or gets no 2xx, nobody else is asked.
The rows that stand out come first, and among them what an account seldom gets: a
colleague gets the same nearly everywhere.

A session keeps its last 20 checks, or fewer with over 5,000 endpoints in all. The
requests of this check and of those below are in HTTP history.

A press on a line in the result of a check below, or of **Send at once**, opens its request.
**Back to Check inputs**, or whichever it was, then stands beside the tabs of Capture and
shows the result again as it was, until another check starts or you switch sessions.

With `sniper-cli`, or ask the [agent](../integrations/agent-panel.md#what-it-may-send):

```bash
sniper-cli access check --host app.example.com --as "user B" --signed-out --dry-run
sniper-cli access check --host app.example.com --as "user B" --signed-out --yes
sniper-cli access show --id <check-id>
```

**Through a cache** asks whether a cache keeps the owner's page where anybody can read it,
as when the app reads `/me;x.css` as `/me` and the CDN keeps whatever ends in `.css`.
The box is there only when a captured answer of the host has a header of a cache, such as
`Age`, `X-Cache` or `CF-Cache-Status`.

**When a cache keeps it, a copy of the owner's page stays there under a random name, so use
a test account.**

For each GET that gave signed out no data it sends at most 17 requests: as the owner at a
form of the address with a random name, such as `/me/<name>.css`, `/me;<name>.css` or
`/me%0a<name>.css`, and then signed out at the same address. **Cache** says **Same**, and
the row stands out, when that gets the data too: "Anybody can read it at
`/me;<name>.css`". Where signed out gets it at a new name as well, no cache is needed, so
it is **Unclear**.

```bash
sniper-cli access check --host app.example.com --through-cache --dry-run
sniper-cli access check --host app.example.com --through-cache --yes
```

### Checking whether a change took effect

A 200 does not prove that user B changed an order of user A: some servers ignore the write
and say 200, others do it and say 404. **Check change…** asks the owner. It is in the menu
beside **Send** in Replay, for POST, PUT, PATCH and DELETE.

1. Type the values to send in the Replay tab.
2. **Send as**: a sign-in saved for the host, **Signed out**, **As written** for a field
   that you added yourself, or [**Another site**](#as-another-site).
3. **Look at**: a GET or a GraphQL query that shows the thing. For a transfer whose effect
   is in `/me`, choose that. If it is not in the list, open its page in the app first.

**Send** looks twice as the owner, sends the write, looks again, and once more two seconds
later where nothing changed. The write goes out once, also when no answer comes, and not
at all when a look before it fails or looks signed out. **The change stays**: the result
names the old value, but Sniper does not put it back.

| Verdict | What it means |
| --- | --- |
| **Changed** | The owner gets something else now, such as `status: "open" → "cancelled"`, or a 404 or 410, whatever the write was answered |
| **Unchanged** | The write got a 2xx, and the owner gets the same |
| **Refused** | The write got 401, 403, 404, 405, a sign-in page or a GraphQL error, and the owner gets the same |
| **Unclear** | The result has the reason: the write got a 202, 302 or 500, the last look failed, or every value sent stood there before |

What changes by itself, such as a view counter, is not counted, and a number that then
went much further is **Unclear**. A value that signs somebody in is not shown. **Add
finding…** starts a finding with the change.

**Also send** adds a field that no form of the app has, as some servers store whatever
they are sent. It lists the fields that the look shows and the write lacks, such as `role`
or `price`. Type another value for one, and it goes out in the body of the write. A list
goes into a form only where the form has one already, as `tags[]` or as `tags` twice.
**Look at** goes to a page of the account that sends the write, and the verdict is about
the added fields alone:

- **Changed**: the look has the very value you typed in place of another one:
  `role: "member" → "admin"`.
- **Unchanged**: the field has the value it had, and the look shows another new value of
  the write, or is the sender's own page of the very thing that the PUT or PATCH changes.
- **Unclear**: the look does not show the field, or shows nothing else of the write; the
  server made another value of it; or your value stood there before, or only something new
  has it.

**Leave out** sends the write without one thing that it has, to see whether the server asks
for it: a token against forgery, `approved_by`, `price`. It lists the fields of the body,
the values of the query, the headers of the app and the cookies, by name, or as
`part 2 of the body` where the name can be a secret. **Changed** then means that the write
takes effect without it. **Without what names the thing, such as an `id`, a write can
change more than that one**, so choose with care. A write goes out with an added field or
without one thing, not both.

```bash
sniper-cli access change --tab-id <tab-id> --as "user B" --dry-run
sniper-cli access change --tab-id <tab-id> --look 118 --as "user B" --yes
sniper-cli access change --tab-id <tab-id> --look 118 --also role=admin --yes
sniper-cli access change --tab-id <tab-id> --look 118 --leave-out approved_by --yes
```

`--dry-run` lists the requests to look at, and without `--look` it is the first of them.
The agent can do this too.

#### As another site

**Another site** in **Send as** shows what happens when a page of any site has the
person's browser send the write (CSRF). It is there for a POST that a cookie signs in.

**The write goes out once, and what it changes stays.** It has the cookies that a browser
sends from there, the `Origin` of another site, or `null` for a form, and no `Referer`.
The query and the body go as you wrote them, with a token against forgery too. JSON goes
as `text/plain`, and the app's own headers stay behind. **A server that reads only JSON
sees an empty body then, and can take a delete of one for a delete of all.**

Nothing goes out for:

- a PUT, PATCH or DELETE, or a body that is no form, plain text or JSON, as a browser asks
  the server first;
- a write whose sign-in cookie HTTP has with `SameSite=Lax` or `Strict`;
- a write with a header that such a page cannot send and without which the server can do
  more, such as `Idempotency-Key`, `If-Match` or a method override.

There is no verdict, and no finding by itself. The result says:

- what the write was answered: `The write answers 302 to /account.`;
- what changed: `email: ada@example.com → eve@example.com`, or
  `Nothing changed in /account.` A change with `The page showed it once` was gone two
  seconds later;
- what such a page has to know or cannot send:
  `"_token" went out with its value and was not tried without it. It went without x-team.`

A new value that can be a secret, such as a recovery code, is `(hidden)`. Open the last look
to see it.

When something changed and such a page has nothing secret to know, any site can make the
change: **Add finding…** starts a finding, and you choose its severity. To see whether the
server asks for a token that went along, choose **Leave out…** below the result, then
**Send**: the same write goes out once more without it. Type other values in the tab first
where the first one changed something, as the look cannot show the same change twice.

```bash
sniper-cli access change --tab-id <tab-id> --as-another-site --dry-run
sniper-cli access change --tab-id <tab-id> --as-another-site --yes
sniper-cli access change --tab-id <tab-id> --as-another-site --leave-out _token --yes
```

Without `--look` it takes a captured GET of what the request changes. Where HTTP has none,
nothing goes out: open that page in the browser first, or name another GET.

### Trying ways around a 403

A 403 is often made by a proxy in front of the app, and the two can read one address in
two ways. **Try ways around** tells whether the app answers what the proxy should have
refused. Right-click a GET or HEAD that got 401 or 403, in HTTP history or in **Scan ▸
Access**, and choose **Check ▸ Try ways around…**. The host has to be in Scope.

**Try** sends the refused request and up to 24 ways to write it, one after the other and
with the same sign-in, at most 52 requests:

- The path: `/`, `;`, `.json` or `%20` at its end, `//`, `/./` or `/x/..;/` for a slash, a
  letter as `%61`, capital letters, `v1` for a later version, and the like.
- `X-Original-URL` and `X-Rewrite-URL` with the path, and a request for `/`.
- The headers that name the client's address, such as `X-Forwarded-For`, with `127.0.0.1`.

The method, the host and `Host` stay as they are. A 2xx counts only when a path that does
not exist gets something else in the same way.

| Result | What it means |
| --- | --- |
| **Same as #118** | The answer is what another sign-in was given in #118 |
| Listed without it | It got through. Look at what it shows, then **Add finding…** |
| `3 answer so for any path` | A path that does not exist gets the same |
| `2 unclear` | A 5xx, no answer, an empty one, a page that is another one each time, or a refusal with status 200. `sniper-cli` names them |

When something got through, the refused request goes out up to eight times more. If it
gets through too, the refusal is gone by itself and there is no result. A 429 ends the
check, as do three ways in a row without an answer.

With `sniper-cli`, or ask the agent:

```bash
sniper-cli access around --request 12 --dry-run
sniper-cli access around --request 12 --yes
```

### Trying a request as another site

A page of any site can make a browser send a request with the person's cookies. **Try as
another site** tells whether such a page can read the answer too (CORS), or open a
WebSocket. Right-click a signed-in GET with a 2xx, or a WebSocket with status 101, in HTTP
history and choose **Check ▸ Try as another site…**. The **⋯** menu of a CORS finding has
it as well. The host has to be in Scope. For a POST, PUT, PATCH or DELETE see
[below](#a-write-as-another-site).

**Try** sends at most 15 requests: the request as it is, signed out, and without the
headers that the app adds, as a page of one of these would send it:

- any other site, and a frame in a sandbox (`null`);
- one that looks like the site: `https://app.example.com.<random>.example.net`,
  `https://<random>example.com` or `https://appxexample.com`;
- another subdomain, and the site itself over http.

An answer that is a script, as JSONP or `var user = {…}`, is asked for as one too, since
any page can run it. Of a WebSocket only the handshake goes out, and no frame; Sniper
listens for one second.

It is a finding when such a page gets the person's own data and somebody signed out does
not:

- **High** for any other site, also one that only looks like it.
- **Medium** when HTTP history has no `Set-Cookie` of a cookie that the answer needs:
  nobody knows then whether a browser sends it.
- **Low** for a subdomain or a page over http, or when only a true or false differs signed
  out.

What it does not tell:

- A cookie with `SameSite=Lax` or `Strict`, without a `SameSite`, or `Partitioned`, stays
  out, as in Chrome. Where the answer needs it, at most a subdomain is found.
- A WebSocket that does the same signed out is unclear: it is public, or it signs in
  later. So is one that says something else, or less, to the other site.
- A script that begins in another way, such as `var isLoggedIn = true;`, is not tried:
  where its cookie goes along, the result is unclear.
- A request that signs in by a header alone is not sent. A browser adds none by itself but
  `Basic`, `Digest`, `NTLM` and `Negotiate`, and this check does not try these.

A 429 or 503 ends the check. **Retest** works for the finding.

With `sniper-cli`, or ask the agent:

```bash
sniper-cli access other-site --request 12 --dry-run
sniper-cli access other-site --request 12 --yes
```

#### A write as another site

A POST, PUT, PATCH or DELETE can change data, so it goes out **once at most**. Before that
Sniper asks the server by OPTIONS, as a browser does, for each of the origins above. That
changes nothing. The first one that the server lets through is the one that the write goes
out from.

- Where the server lets none through, a browser does not send the write, and neither does
  Sniper. Only a POST with a form or plain text and no header of the app needs no question,
  and goes out whatever the server answers.
- A page can send any other POST in that way too: as plain text, and without the headers of
  the app. Whether the server takes that was not tried, so the result is unclear.
- The write keeps all that it has, as without what names the thing it could change more
  than that one. A cookie that a browser holds back stays behind, and the dialog names it
  before the start, as `goes` of `--dry-run` does.
- It is a finding when the answer to the write allows that origin too, is the one that you
  got, but for a time or a random value, and HTTP shows the same write refused signed out:
  **Medium**, or **Low** for a subdomain, a page over http, or an answer with only a true
  or false in it. There is no **Retest**, as that would send it once more.
- The check does not send the write signed out. Where HTTP has no such refusal the result is
  unclear, as everybody may get that answer. Where HTTP has the same answer signed out,
  nothing goes out.
- A token in the address, the body or a header, such as `X-CSRF-Token`, goes along too. The
  result is unclear then, and names it, as such a page has to know it.

**Leave the POST out**, or the PUT and so on, asks by OPTIONS alone. An origin that is let through is a lead then,
and no finding. The result is about the answer. Whether the write took effect is
[Check change](#as-another-site).

```bash
sniper-cli access other-site --request 21 --ask-only --yes
```

### Checking the token of a request

**Check token** tells whether a server takes a JWT that nobody signed. Right-click a GET
or HEAD with a 2xx that a JWT signs in, in a header or a cookie, and choose **Check ▸
Check token…**. In Replay it is in the menu beside **Send**. The host has to be in Scope.
The dialog says how many requests go out at most.

**Check** sends the request as it is, without what else may sign in, and without the token.
Then it sends it with forged ones, and with the signed one again:

| Token | Finding |
| --- | --- |
| One bit of the signature is another one | JWT accepted with a broken signature (Medium) |
| No signature; `alg` `none`, `None`, `NONE` or `nOnE` | JWT accepted without a signature (High) |
| RS, PS or ES signed as HS256 with the public key | JWT accepted with the public key as its secret (High) |
| One more claim, beside the old signature | None |

It is a finding when a forged token gets the same as the signed one, twice, and the
request without a token does not. Where a broken signature is taken, the next two are not
tried. Before you report a broken signature, look whether the answer has anything of the
person's: a page that is the same for everybody who has a token does this too.

The public key comes from HTTP history: a JWKS, a certificate or a PEM of the site or the
issuer. When the result says that the key was not tried, open the address that has it,
such as the JWKS of the issuer, and check again.

A check is of one request, and another folder of the host can have another verifier. Below
the result stands where else HTTP has a token of the same account, at most three:
`The same token also signs in /api/v1 (12 requests). Not checked there.` Press it to open
one of these requests.

What it does not do:

- It sends no token in the name of somebody else: an app that reads no signature can make
  or change that account.
- A cookie or header beside it that may sign in too, with a value of eight characters or
  more, never goes out with a forged token. When the answer needs it, the result is unclear.
- Of several tokens it tries three at most, and names the others after "Not tried".
- It does not start when the token has ended and something beside it may renew it, when
  the token shares its cookie with something that may renew it, or when it stands in the
  address too.

The result is unclear too when only the token with one more claim is taken, or the signed
one is refused at the end. A 429 or 503 ends the check.

When the token is signed with a known secret, such as a published example, the result says
so too. A finding names the header or the cookie and the claims, and never
has the token. **Retest** tells a repair from a token that has ended.

With `sniper-cli`, or ask the agent:

```bash
sniper-cli access token --request 12 --dry-run
sniper-cli access token --request 12 --yes
```

### Checking the values of a request

**Check inputs** tells which values of a request the server takes for more than text: in a
query, a template, a path or an address. Right-click a request in HTTP history and choose
**Check ▸ Check inputs…**. The host has to be in Scope. The dialog names the values and
says how many requests go out.

Before you press **Check**:

- **It can change data.** Each request of a POST, PUT, PATCH or DELETE can. What it made
  stays on the server, and the result says how many answers were 201.
- **It can lock an account.** A password, a PIN or a code in the request goes out as it
  was captured, again and again, and may be wrong by now.
- In a sign-in, each request with another value is a failed one. A server that counts them
  for your IP address can lock that out, even with the right password.

With a password, a PIN or a code, nothing goes out when the captured answer is a 4xx or is
missing, and the check ends when the first answer is not the captured one.

The values are those of the query, of a form, of JSON and of XML, and the IDs in the path: at
most 10 in all. Those of XML have their path as a name: `order/item` is a text and `order/@id`
an attribute, and in SOAP the path begins in the body. A value behind a `<key>`, as in a
plist, has its place in the path, `dict/string[2]`, as the key can be a secret. Cookies and
headers are not tried. Nor are these, which the dialog names, as in `Not tried: pin`:

- passwords, PINs, one-time codes, API keys and tokens, by their names;
- in a sign-in, all but the name of the user;
- `arg0`, `arg1` and the like of an operation in XML such as `signOn` or `checkPassword`. For
  another operation the dialog says that nothing names them, as one can be a password;
- in a request that can change data, a number of four to eight digits, unless its name
  says that it counts something;
- numbers in JSON, and every value in multipart forms;
- a header of SOAP, and an XML body with a DTD of its own, in another encoding than UTF-8, or
  with an error.

The request as it is goes out three times, or six where the page changes by itself, and up
to seven times more after a reaction. For each value at most 18 requests go out in which
it is changed, 22 in a sign-in with a password, and more where it is tried as a path (16),
a redirect (11), a header (3) or an address at your OAST server (2, one more for the check,
and four more where it was called). An XML body gets up to 11 more, and 3 to 7 on top while OAST
is on. A request that can change data, names a user or has a password, a code or a key goes
out as it is once more after each two of these.

| What goes out | What it finds |
| --- | --- |
| `'` and `''`, `"` and `""`, `\` and `\\` | Medium: the value stands between quotes in a query or a script |
| `/0` and `/1` behind a number | High: the server works it out, as a query without quotes does |
| `/*x*/` and `/x*/` behind any other value | High: the server steps over a comment, as in `ORDER BY` |
| `x/../1002` for an ID | Medium: the value is put in the address of another request |
| A calculation in `{{ }}`, `${ }`, `#{ }` and `<%= %>` | High: a template engine works it out |
| `{"$eq":"bob"}` or `name[$eq]=bob` for the user, in a sign-in with a password | High: a database such as MongoDB reads an operator, so `$ne` signs in without the name |
| `<`, `"`, `'` and `</script` | Medium: they come back in the page unescaped. Not tried in XML |
| `/etc/passwd`, `win.ini` or `/proc/version` in place of a path | High: the server opens files outside the folder that is meant |
| An address at `example.com` in place of one that the answer leads to | Low, or Medium in a sign-in: a redirect to whatever site the value names |
| A line break and a header behind it | Medium: the header comes back as one of the answer |
| An address at your OAST server | High: the server opens it. Low: it only looks up the host |
| A `DOCTYPE` in an XML body, with an entity of `/etc/passwd` or `win.ini`, or of an address at your OAST server | High: the parser opens external entities (XXE). Low: it only looks up the host |

The last five go out only where they fit:

- **A path**: the value looks like one, as `invoice.pdf`, or has a name such as `file`.
  Where the request may change that file it gets `/proc/version`, which nothing can.
- **A redirect** or **a header**: the captured answer leads the browser to the value, or
  has it in a header. Sniper does not open the address.
- **OAST** is on, and the value is an address or has a name such as `webhook`. The check
  waits 10 seconds for callbacks. After one it tries that address twice more, 10 seconds
  each, beside one that nothing should call: a filter can call whatever it sees, when its
  turn comes. Later callbacks are in **Capture ▸ OAST**.
- **A `DOCTYPE`**: the body is XML. An entity with a made-up word goes first, in the place of
  one value at a time, at most five. The file is asked for only where that word comes back.
  The finding needs the text of the file, or a call. An address in an entity that the body
  does not use tells a filter that calls each one. That the server puts in the word is no
  fault, and the result says it.

`$eq` goes out in no other request: an app that expects a text can ignore the whole
filter, and a request that closes one account then closes all. To try it, write
`name[$eq]=bob` in Replay.

A value that reacts in the same way each time is in **Findings**, and its line in the
dialog opens it. Other results:

| Result | What it means |
| --- | --- |
| `Nothing reacted` | The value can still be unsafe: an app can answer a failed query as it answers no result |
| `2 values unclear` | Nothing is written, for example because the page changes too much by itself or a firewall answers for the app |
| `Each request got 401`, or `the request as it is gets another answer now` | The session is over, the link was used or the server blocks the check. Capture it again |
| `The server refuses a DOCTYPE` | No entity gets in. A firewall in front can be what refuses it |
| `file is read as a path` | The server reads it as one, but gave no file outside its folder. Nothing is written |

A 429 or 503 ends the check, as do three requests in a row without an answer. After
**Stop**, only a file, a redirect or a header that was found by then is in **Findings**.

**Retest** works where the two answers had different statuses, and for a template, a file,
a redirect and a header. For others choose **Check inputs…** again. Of a POST only the
request with the bug goes out, once, so **Gone** can be a session that is over whose
answer looks like the captured one, and **Still there** a server that fails each time
with the same answer.

With `sniper-cli`, `--yes` also says that a password may go out again, and a request that
can change data needs `--can-change`. The agent can check a GET or HEAD alone.

```bash
sniper-cli findings check-inputs --request 12 --dry-run
sniper-cli findings check-inputs --request 12 --yes
sniper-cli findings check-inputs --request 14 --can-change --yes
```

### Guessing parameters

**Guess parameters** looks for names that an endpoint takes and that no page, script or
answer shows, such as `debug` or `include_deleted`. Right-click a GET or HEAD in HTTP
history, choose **Check ▸ Guess parameters…**, then **Query** or **Headers**. The host has
to be in Scope. The dialog says how many names and requests go out.

- **Query** has names that this session knows from the site, then some 1,450 that apps
  often have. 32 flags, such as `debug` and `is_admin`, go out with `1` and `true` too.
- **Headers** has some 100 that servers and frameworks read, such as `X-Forwarded-Host`.
  Each address has a random name in it, so that a cache keeps the answer from others.
- A value of the query that is a list of fields, such as `expand=tags,uploader`, also goes
  out with up to 30 other fields of the captured JSON answer. The dialog says for which.
- Names that sign in are left out, and so are those that say what to do, such as `delete`.

Many names go out in one request, each with a random value such as `7-k3f0a9c41b7d2e85`.
An app can keep the value of a name such as `lang` or `per_page` for your account. A
password, a PIN or a code in the request goes out each time and can lock the account, as
in [Check inputs](#checking-the-values-of-a-request).

A name counts when it does the same five times and a made-up one, in a request of its own,
does nothing.
Its line opens the request in HTTP history, and **Check inputs** beside a name of the
query goes on with that request. In a terminal: `sniper-cli findings check-inputs
--request` with the `number` of the name. The result can be:

- `include_deleted changes the answer`, or `debug=1 changes the answer`.
- `lang comes back in the page`: its value stands there, so look at how it is escaped.
- `expand also takes owner: password_hash, totp_secret and 4 more fields`: the answer has
  these fields when the list has `owner` too. The values are in the request that the line
  opens.
- `X-Forwarded-Prefix comes back in the page, and the cache gives that page to others`:
  where the answers show a cache, such a header goes once more to an address with a random
  name in it. That address is then asked for signed out and without the header, and the
  cache still answered with the value.

**Findings** has one Info finding with all the names of the query and one with those of
headers. A page that a cache gives to others is a Medium finding of its own. A later run
that was not stopped replaces the ones of its kind.

What it does not tell:

- Names that do something only together are not named. The result says when there may be
  some.
- Where the page changes by itself, that part and all numbers are left out. When less than
  half of it holds still, only the status is compared.
- Where a server refuses each name that it does not know, nothing can be found.
- For a list, only new fields below the field itself, or in a list of the things whose IDs
  it has, count. An app can put them elsewhere.
- Where the answers show a cache, Sniper first asks whether it tells addresses with other
  names apart, and the run ends if it does not. A cache that keeps a page only after many
  requests, or several that answer in turn, can still give the answer to a guess to others.

A 429 or 503 ends the run, as do three requests in a row without an answer, or another
page than before, such as that of a firewall.

With `sniper-cli`, or ask the agent:

```bash
sniper-cli findings guess-parameters --request 12 --dry-run
sniper-cli findings guess-parameters --request 12 --yes
sniper-cli findings guess-parameters --request 12 --in headers --yes
```

### Finding the request that caused a callback

While OAST is on (**Capture ▸ Settings ▸ OAST**), right-click the request in Replay
or the Fuzzer and choose **Insert OAST payload**: a new one goes in at the caret, or
in place of the selection. When a callback comes, select it in **Capture ▸ OAST**.
Above its data stands the request that carried the payload, `Sent in #123 POST
/api/import`; press it to open that request. A payload that was sent more than once
has a line for each. BOAST gives a session one ID, so there every request with one
of its payloads is listed.

## Where sessions live on disk

A session holds its own captured traffic, scope, replay tabs and settings.
Sessions live under the data directory: `~/.sniper` by default, or whatever
`SNIPER_DATA_DIR` names. `session list` shows each session's `storage_path`. A
new session starts empty and becomes the active one at once. The session list
left of every tool opens a session in one click; the button at the left end of
the top bar hides it. To rename a session, double-click its name on the Session
screen, or right-click it in the list and choose Rename session, then press
Enter, or run `session rename --id <id> --name <name> --yes`.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  session create --name 'orders-api' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session switch --id <id> --yes
```

The data directory holds `certificates/`, `sessions/`, `runtime-state.json`,
`startup-settings.json` and `ui-settings.json`. Each session directory holds
`snapshot.json`, `state.json`, `workspace.json`, `fuzzer.json`, `transactions.ndjson`,
`transactions.meta.ndjson` and two `.journal` files. When they are used, saved
sign-ins are in `sign-ins.json`, the Agent panel's conversation is in `agent.json`,
and relayed connections are in `tcp-history/`. Sniper reads bodies back from
`transactions.ndjson` by byte offset, so do not edit these files while Sniper is
running.

## What the CLI hands back

Captures are stored as sent, and nothing redacts them. `capture http get`
returns cookies, `Authorization` headers and request bodies to anything you pipe
it into: a log file, a pasted snippet, a coding agent. You decide what leaves the
machine.

The local API has no authentication on its default loopback bind, so any process
running as you can read the capture. If `SNIPER_UI_ADDR` binds a non-loopback
address, clients from another host need the one-time bootstrap token Sniper
prints at startup.

Without `--api`, `sniper-cli` connects to the instance named in
`runtime-state.json` in the data directory: `$SNIPER_DATA_DIR` if set, else the
default one, which may not be the one you started. Pass `--api` when more than one
instance is running.

## What this does not do

- Sniper captures only clients that use the proxy.
- Certificate-pinned apps reject the Sniper root. Add their hosts to
  **TLS passthrough** under **Capture ▸ Settings** to tunnel their traffic
  through unread. This holds for a client that connects to an address too, by
  the name it asks for in TLS. An address in the list passes every name on it,
  one in **Out of scope** too, because Sniper does not read that tunnel.
  **hosts not read**, beside the number of requests in HTTP history, lists the
  hosts whose app refused the certificate or hung up, with a button that passes
  each through. `sniper-cli capture http unread` prints the same list.
- The MITM path speaks HTTP/1.1 to the client, except to one that offers HTTP/2
  alone, as gRPC clients do. So it is not the tool for an HTTP/2-specific problem
  of a browser.
- `sniper-cli manifest` lists what the CLI covers. The in-scope history toggle and
  the Tools tab are not in it.
- Findings of the passive scan come from traffic that already flowed; nothing
  crawls or probes a target on its own. Each issue is listed once per host,
  endpoint or value, and links to the first request that showed it.

## Cleaning up

Stop the throwaway instance and delete its `SNIPER_DATA_DIR`, which holds its
capture, root CA and session files. Some commands write outside it:
`sniper-cli skills install` writes to the Claude and Codex skill directories, and
`SNIPER_INSTALL_CLI_PATH=1` edits your shell profile.

<!-- {% endraw %} -->
