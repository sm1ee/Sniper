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
from http.server import BaseHTTPRequestHandler, HTTPServer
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

HTTPServer(("127.0.0.1", 18911), Upstream).serve_forever()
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
`--status-range`, `--mime`, `--since`, `--hide-browser-requests` and `--query`,
plus `--page` for pagination metadata. `--query` matches request metadata only: method, host,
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

## Reading one transaction

Click a row in the UI to open the detail panel. From the CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

The result has `method`, `scheme`, `host`, `path`, `status`, `duration_ms`, and
`request` and `response` objects. Each holds `headers`, `body_preview`,
`body_size`, `body_encoding`, `content_type` and `preview_truncated`.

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
findings** forgets them.

**Copy report**, in the menu of a row, writes the finding up in Markdown for a bug
bounty program: what is wrong, the request to send, the part of the response that
shows it, and what the last retest said. On a closed row it takes all of them, up to
100. Values whose name says that they sign in are replaced with `[hidden]`, and so is the
code of a link that has `reset`, `verify`, `activate`, `confirm` or `password` before it in
the path, also in `Referer` and `Location`. A code that does not look random is shown, and
so is that of another link. What is hidden in the request and the response is hidden in
the title and the text of the finding too, from 8 characters on. Where Findings lists a
file, a secret, source code, an error, a comment or a password form in that response, the
report leaves the body out, as it can have more passwords, and names the line where the
rule knows it. Read the rest before you send it to somebody.

**Add finding…**, in the menu of a request in HTTP or in Replay, writes down one of
your own.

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
CLI, `capture http list --since` takes a time or `30s`.

## Filtering by scope

In the UI, the **Scope** tab shows an include list and an exclude list beside the
captured hosts and paths. The **In scope** pill above the HTTP history filters
the table to scope. From the CLI:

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
  `127.0.0.1`.
- A name that is not ASCII is stored in the form a browser sends:
  `bücher.example.com` as `xn--bcher-kva.example.com`.
- One entry can hold several hosts, with commas or spaces between them.
- An entry that names no host is refused, and so is a network such as
  `192.0.2.0/24`. Nothing is saved then.

The API takes the scoped view as `in_scope_only`, but `capture http list` has no
such flag; filter with `--host` instead.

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
**Import cURL**, in the empty Replay tab and the tab menu, reads `-F` forms. It
does not read local files, so a part given as `@file` or `<file` stays empty.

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
override. Without either it goes over HTTPS, whatever the port. Such a request
can go to `127.0.0.1` over plain HTTP if `--host` and `--port` match its `Host:`
header.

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
sniper-cli replay at-once --tab-id <tab-id> --count 20 --look 118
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
of GraphQL. It goes out twice before them and once two seconds after, and the result
begins with what it shows: `10 of 10 gave 200. balance: 100 → -500.` What differs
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

Walk through a service as one user, then right-click a request in HTTP history and
choose **Check ▸ Check access…**, for it alone or for all that is shown. Pick the sign-ins
saved for its hosts, **Signed out**, or both. The line below counts what would go out;
nothing does before **Check**.

Each endpoint goes out once for each choice, and twice as it was captured. What
differs between those two changes by itself and is not counted. **Scan ▸ Access**
shows a column for each account:

| Verdict | The answer |
| --- | --- |
| **Same** | The owner's, with the same status and nothing different that counts |
| **Different** | A 2xx with other data, such as `/me` gives |
| **Refused** | 401, 403, a sign-in page, a 404 or 405 where the owner gets a 2xx, or a GraphQL error without data |
| **Unclear** | Everything else: no answer, one cut off, too large, or with nothing in it |

A row stands out when an account gets **Same** and signed out is not given the data:
**Refused**, **Different**, or any redirect or 4xx other than 429. It is a lead: the
data may be meant for every user. Where signed out gets **Same** too, or **Unclear**
as nearly the same, the page is public: the links in its head change when somebody
signs in. Press a cell to see both responses with the changes marked.

Only GET, HEAD and GraphQL queries go out, one request for each endpoint, the newest
that was answered with a 2xx. Each GraphQL operation is an endpoint, whatever its
variables. Where saved accounts asked for it too, the newest of each goes out. A
value such as that of `route=` or `action=` chooses a page, so each one is an
endpoint. Left out are static files, WebSockets, paths that sign out, GraphQL
mutations and subscriptions, a POST of GraphQL without its text (a persisted query that
sends only a hash), URLs with a key or a one-time code, hosts outside Scope, requests
without a sign-in, what the Fuzzer, a template scan or a check of Sniper tried and got no
2xx for, the random names of **Through a cache** (a request that you check by itself goes
out all the same), and, with **Signed out** off, hosts that none of the accounts is saved
for.
The owner is not asked twice. Sniper knows a saved account by its values, by a part of
them that no other saved account has, such as the cookie of a page without
`Authorization`, or by a token (JWT) that names the same account, such as the one before a
refresh. What it had before an **Update** counts where such a token stood beside it. A row
without a name beside **Owner** can be of an account that you also ticked, so look at whose
data it is.
When the owner looks signed out, gets no 2xx or gets a GraphQL error, the row says so
and nobody else is asked. Each session keeps its last 20 checks, or fewer when they have more than 5,000
endpoints in all. The requests are in HTTP history.

```bash
sniper-cli access check --host app.example.com --as "user B" --signed-out --dry-run
sniper-cli access check --host app.example.com --as "user B" --signed-out --yes
sniper-cli access show --id <check-id>
```

Here `--dry-run` asks Sniper for the counts, the hosts and the accounts that fit.

**Through a cache** asks whether a cache keeps the owner's page where anybody can read
it. When the app reads `/me;x.css` as `/me` and the CDN keeps what ends as a style
sheet, whoever follows such a link leaves their page there. The box is there only when a
captured answer of the host has `Age`, `X-Cache`, `X-Cache-Status` or
`CF-Cache-Status`. It asks signed out, for GET alone, and only where signed out did not
get the data at the plain address:

1. As the owner, at a form of the address with a random name: `/me/<name>.css`, the same
   with `;`, `%3b`, `%0a`, `%00`, `%23` or `%3f` before the name, and
   `/share/%2f..%2fme?<name>` when captured hits show that the cache keeps `/share/`.
2. Signed out, at the same address, when the owner's data came back.
3. When that got the data too, signed out at a new name that the owner never asked for.

The column **Cache** says **Same**, and the row stands out, only when the second gets
the data and the third does not: "Anybody can read it at `/me;<name>.css`". When the third
gets it too no cache is needed, so it is **Unclear**: "Open to anybody under this form".
`X-Cache: HIT` proves nothing, as a sign-in page can be kept too. The first endpoint of
each first part of the path takes up to 17 requests, and the others there get only the
forms that it does not rule out: a form whose answer says too little to judge is asked
again. Where all are ruled out, the pointer over the dash says so. The line in the dialog
counts the most it can be.

A hit leaves a copy of the page in the cache under its random name, so use a test
account.

```bash
sniper-cli access check --host app.example.com --through-cache --dry-run
sniper-cli access check --host app.example.com --through-cache --yes
```

### Checking whether a change took effect

A 200 does not prove that user B changed an order of user A: some servers ignore the
write and say 200, and some do it and say 404. **Check change…**, in the menu beside
**Send**, asks the owner. It is there for POST, PUT, PATCH and DELETE.

Type the values to send in the Replay tab. **Send as** is a sign-in saved for the
host, **Signed out**, or **As written** for a field you added yourself, such as
`is_admin`. **Look at** is a GET that shows the thing: the newest ones in HTTP of the
same path, then of the path above. For a mutation of GraphQL it is a query of the same
address, by its name. Those of the account in **Send as** are not listed:
what it could see before says nothing of what is somebody else's. When there is none,
as for a transfer whose effect is in `/me`, choose one of the host's other requests, or
open the page that shows it.

**Send** looks twice as the owner, sends the write once, and looks again. Where that
look shows no change, another one two seconds later has to agree before it says
**Unchanged**. The write never goes out a second time, also when no answer comes. When the first look is no
whole 2xx, or looks signed out, the write does not go out. A GET from before its owner
signed in again goes out with the sign-in saved now, and the result says so.

| Verdict | What it means |
| --- | --- |
| **Changed** | The owner is given something else now, such as `status: "open" → "cancelled"`, or a 404 or 410. What the write answered does not count |
| **Unchanged** | The write got a 2xx, and the owner is given the same |
| **Refused** | The write got 401, 403, 404, 405, a sign-in page or a GraphQL error, and the owner is given the same |
| **Unclear** | Nothing can be said, with the reason: only times differ, a list has another order, the last look failed or came from a cache, the write got a 202, so the server may do it later, or every value sent stood there before, also when the write was refused |

What differs between the first two looks, such as a view counter, is not counted. A
number that then went much further is **Unclear**: `stock: 497 → 96, by itself -1 each
time`.
Changed names the old value, but Sniper does not put it back. **Add finding…** starts a
finding with it. A value that signs somebody in is not shown. The requests are in HTTP
history.

Some servers store whatever they are sent, also a role that no form of the app has.
Open **Also send**: it lists the fields that the look shows of the same thing and the write does
not have, such as `role` or `price`, or `user.role` where it goes into an object of the
body. Type another value for one, and the write goes out once with it added beside the
fields of the same thing: in its JSON, the input of its GraphQL mutation, its form (as
`user[role]` beside `user[name]`), or as a step of its own in JSON Patch. A list goes into a
form as the form writes one: `roles[]` for each item beside a `tags[]`, or `roles` for each
beside a `tags` that is there twice. A form that shows neither is refused. **Look at** goes
to a page of the account that sends the write, if HTTP has one: another account's shows
nothing of what the sender got. The verdict is then about these fields alone:

| Verdict | What it means |
| --- | --- |
| **Changed** | The look has the very value you typed, in place of another one: `role: "member" → "admin"` |
| **Unchanged** | The field has the value it had, and the look shows another value of the write, or is the sender's own page of the thing |
| **Unclear** | The look does not show the field or nothing else of the write, the server made another value of it, the value stood there before, or only something new shows it, as a new order can be `open` by itself, or another place than that of the thing, as `requested.role` beside `role` |

To add a field to a request of your own account choose **As written** in **Send as**.

```bash
sniper-cli access change --tab-id <tab-id> --as "user B" --dry-run
sniper-cli access change --tab-id <tab-id> --look 118 --as "user B" --yes
sniper-cli access change --tab-id <tab-id> --look 118 --also role=admin --yes
```

`--dry-run` lists the requests to look at. Without `--look` it is the first of them. With
`--also` it says where each field goes, and with `--as-another-site` how the write goes.

#### As another site

**Another site** in **Send as** shows what happens when a page of any site has the person's
browser send the write (CSRF). It is there for a POST that a cookie signs in.

The write goes out once, as such a page can send it: with the cookies that a browser
sends from there, an `Origin` of another site and no `Referer`. JSON goes as
`text/plain`, with the same bytes: a server that reads only JSON sees an empty body. An
`Authorization` of Basic, Digest, NTLM or Negotiate goes along, as a browser keeps it and
sends it by itself with a form that opens the page. The query and the body go as you wrote
them, with a token against forgery too: without a part of it, a delete can be one of all.
Only the app's own headers stay behind. The dialog says all this before the write goes out.

Nothing goes out for:

- a PUT, PATCH or DELETE or a body of another type, since a browser asks the server first;
- a cookie that HTTP has with `SameSite=Lax` or `Strict`;
- a write with `Idempotency-Key` or another header against a second payment, `If-Match`,
  `If-Unmodified-Since`, a header that changes the method, or one with which the server
  only checks a form, as `X-Up-Validate`. Such a page cannot send them, and without them
  the server can do more.

There is no verdict, and no finding by itself. The result says:

- what the write was answered: `The write answers 302 to /account.`;
- what changed, and is there two seconds later too: `email: ada@example.com →
  eve@example.com`, or `Nothing changed in /account.` If that last look is stopped or
  fails, the change that the one before it showed stays, beside the reason;
- what such a page has to know or cannot send: `Another site has to know "_token". It went
  without x-team.` It names each value that is no plain word, short number, address or date.

A new value is shown where it is one that you sent. Of another one `(hidden)` stands there
where it can be a secret, as new recovery codes are, or a number of more than three digits
that is not near the one before. Open the look to see it. A part of an address that is no
plain word or number, such as the secret of a link, is `(hidden)` too.

Where something changed, **Add finding…** starts a finding with all this, if any site can
make the change, and you choose its severity. To see whether the server asks for a token,
take it out of the request and send it again.

```bash
sniper-cli access change --tab-id <tab-id> --as-another-site --dry-run
sniper-cli access change --tab-id <tab-id> --as-another-site --yes
```

### Trying ways around a 403

A 403 is often made by a proxy in front of the app. The two can read one address in
two ways, and then the app answers what the proxy should have refused. Right-click a
GET or HEAD that got 401 or 403, in HTTP history or in **Scan ▸ Access**, and choose
**Check ▸ Try ways around…**. The dialog says how many requests go out at most, 52 or fewer.

**Try** sends the refused request, up to 24 ways to write it, and the refused request
again, one after the other and with the same sign-in:

- The path: `/`, `/.`, `;`, `;.json`, `.json`, `%20` or `%09` at its end, `//`, `/./`,
  `/x/..;/` or `/x/%2e%2e/` for a slash, a letter as `%61` or `%2561`, capital letters,
  and `v1` where it has a later version.
- `X-Original-URL` and `X-Rewrite-URL` with the path, and a request for `/`.
- The headers that name the client's address, such as `X-Forwarded-For`, with
  `127.0.0.1`.

The method, the host and the `Host` header stay as they are. A way that is answered
with a 2xx goes out once more to a path that does not exist, and counts only when that
one gets something else. For the two headers with the path, it goes out to that path
once more: a page that is another one each time says nothing. So start pages and apps
that say 200 to all are not listed.

| Result | What it means |
| --- | --- |
| **Same as #118** | The answer is what another sign-in was given in #118 |
| Listed without it | It got through: a 2xx that no other path gets. Look at what it shows |
| `3 answer so for any path` | A path that does not exist gets the same |
| `2 unclear` | A 5xx, no answer, nothing in it, a page that is another one each time, or a text that says no with status 200. `sniper-cli` names them |

When something got through, the refused request goes out up to eight times at the end:
one server of several may refuse nothing. When one of them is not refused, there is no
result: the refusal is gone by itself. A 429 ends the check, and so do three ways in a row without an answer.
The requests are in HTTP history.

```bash
sniper-cli access around --request 12 --dry-run
sniper-cli access around --request 12 --yes
```

### Trying a request as another site

A page of any site can make a browser send a request with the person's cookies. To see
whether such a page can read the answer too, right-click a signed-in GET in HTTP history
and choose **Check ▸ Try as another site…**. The dialog says how many requests go out at most.

**Try** sends the request as it is, signed out, and as a page of another site would send
it: without the headers that the app adds, and with one of these origins at a time.

| Origin | For a site at `https://app.example.com` |
| --- | --- |
| Any other site | `https://<random>.example.net` |
| A frame in a sandbox | `null` |
| Begins as the site | `https://app.example.com.<random>.example.net` |
| Ends as the site | `https://<random>example.com` |
| Any letter for a dot | `https://appxexample.com` |
| Another subdomain | `https://<random>.example.com` |
| Without TLS | `http://app.example.com` |

It is found when the answer allows that origin and credentials, is the person's own, and
is not given to who is signed out. The finding can be retested. A subdomain and a page
over http are Low, and so is an answer that differs signed out by a true or false alone.

Any page can run a script, whoever allows its origin. An answer that calls a function,
as JSONP does, or that sets a variable, as in `var user = {…}`, is therefore asked for as
a script too, with a `Referer` of another site and without one. It counts for nothing
where a browser would not run it: with `X-Content-Type-Options: nosniff` and a type such
as JSON, or with `Cross-Origin-Resource-Policy`. A script that begins in another way, as
with `var isLoggedIn = true;`, is not tried as one: where its cookie goes along, the
result is unclear.

A WebSocket is a row with status 101. Its server has to look at the origin itself: it is
found when it opens for another site, and signed out it does not. Only the handshake goes
out, and no frame. Sniper listens for a second behind it, because many servers look at
the cookie and the origin only once it is open, and hang up then. One that does the same
signed out is unclear: it is public, or it signs in by its address, its first message, or
the cookie later on. So is one that says something else, or less, to the other site
behind its first message: many servers refuse there.

A browser has to send the cookies that the answer needs, too. Sniper reads that from
their `Set-Cookie` in HTTP history: with `SameSite=Lax`, `Strict` or none, or
`Partitioned`, a browser does not send one from another site. The request then goes out
without it, and when the data does not come, at most a subdomain is left. When HTTP
history has no `Set-Cookie` of a needed one, the result says so, and the finding is
Medium.

A request that signs in by a header such as `Authorization` alone is not sent: a browser
adds none by itself. A 429 or 503 ends the check. The **⋯** menu of a CORS finding has
**Try as another site…** as well.

```bash
sniper-cli access other-site --request 12 --dry-run
sniper-cli access other-site --request 12 --yes
```

### Checking the token of a request

Right-click a GET or HEAD that a JWT signs in, in a header or a cookie, and choose
**Check ▸ Check token…** to see whether the server looks at the signature. In Replay it is in the
menu beside **Send**. The dialog says how many requests go out at most.

**Check** sends the request as it is twice, without the token, and then with tokens that
nobody signed:

| Token | Finding |
| --- | --- |
| One bit of the signature is another one | JWT accepted with a broken signature (Medium) |
| No signature; `alg` `none`, `None`, `NONE` or `nOnE` | JWT accepted without a signature (High) |
| RS, PS or ES signed as HS256 with the public key | JWT accepted with the public key as its secret (High) |
| One more claim, beside the old signature | None |

The public key is taken from HTTP history: a JWKS, a certificate or a PEM from the
issuer of the token or from the site itself. Of a JWKS it is the key with the `kid` of
the token. A key of RSA is tried as `PUBLIC KEY` and as `RSA PUBLIC KEY`. Without a key the
result says that the public key was not tried.

It is a finding when such a token gives the same as the signed one, twice, and the request
without a token does not. `alg` `none` and the public key are tried only where a broken
signature is refused. Where it is taken, check whether the answer has anything of the
person's: a page that is the same for everybody who has a token does this too. Sniper does
not try whose the token is, as an app that reads no signature can make or change an
account for another name.

The result is unclear when only the token with one more claim gives the same, as a session
that is kept by its signature does that too, and when the signed token is refused at the
end. A 429 or 503 ends the check.

A cookie or a header beside the token that may sign in too, or renew it, goes out in the
request as it is and never beside a forged token. That is each value of eight signs or
more that is no number and no date, but for the headers of browsers and usual libraries,
the key of an app and the cookies of analytics and firewalls, whose names have no `sess`,
`auth` or `token` in them. When the token does not sign in without it, or without another
token, the result is unclear and no forged token goes out.

Of several tokens, the check tries the one that the answer needs, and then each other one
that gets the answer by itself, three at most. One that ends later may renew the others:
none goes out without it where the answer needs it, and it is not tried by itself. Where
a token of the request got no forged one, the result names it after "Not tried" and is
unclear.

The check does not start when a token has ended since and something beside it may renew it,
when both are in one cookie, or when the token stands in the address too.

When the token is signed with a known secret, such as a published example, the result
says so, and nothing is sent for that. The finding names the header or the cookie and the
claims, and never has the token. **Retest** sends the signed token too when the forged one
is refused: that tells a repair from a token that has ended.

```bash
sniper-cli access token --request 12 --dry-run
sniper-cli access token --request 12 --yes
```

### Checking the values of a request

Right-click a request in HTTP history and choose **Check ▸ Check inputs…** to see which of its
values the server takes for more than text. The dialog names the values and says how
many requests go out: three, or six where the page changes by itself or since it was
captured, at most 22 for each value, and more for a value that is tried as a path, as an address or in a header. The
host has to be in Scope.

The captured answer is the measure. Where the request as it is gets another one by now, as
for a link that was used, the check ends after one or five requests: capture it again.

The values are those of the query, of a form and of JSON, and the IDs in the path, at
most 10. Cookies, headers, passwords, PINs, one-time codes, API keys and tokens are left
out by their names: a few wrong ones can lock an account. So is a field that a captured
page has as `type=password` and, in a request that can change data, a number of four to eight digits
under a name that does not say what it counts. Of a request that signs in, only the name
of the user is tried. Numbers in JSON, XML and forms in parts are not tried either. The
dialog and the result name what is left out: `Not tried: pin`.

A password, a PIN or a code in the request goes out as it was captured, never another
one. If it is wrong by now, the account can lock, so the dialog names it and says how
often it goes out. Where the first request gets another answer than the captured one, the
check ends there; behind `Authorization: Basic` the status alone tells. With a 4xx status
in HTTP, nothing goes out.

In a request that can change data, names a user, or has a password, a code or a key, the
request as it is goes out behind each two others: many servers lock an account at three
wrong ones in a row. In a request that signs in, the others are failed sign-ins. A server
that counts them for your address can lock that out, even with the right password.

For each value **Check** sends, one after the other:

| What goes out | What it finds |
| --- | --- |
| `'` and `''`, `"` and `""`, `\` and `\\` | The first is answered in another way, and the second is not: the value stands between quotes in a query or a script |
| `/0` and `/1` behind a number | The server works the value out, as a query without quotes does |
| `/*x*/` and `/x*/` behind any other value | The server steps over a comment, as in `ORDER BY` |
| `x/../1002` for an ID | The value is put in the address of another request |
| A sum in `{{ }}`, `${ }`, `#{ }` and `<%= %>` | A template engine works it out |
| `{"$eq":"bob"}` in place of `"bob"` in JSON, `name[$eq]=bob` in a query or a form, in a sign-in alone | A document database such as MongoDB reads it as an operator: it finds what `bob` does, and a wrong value does not |
| `<`, `"` and `'`, and `</script` where the `<` stands in a string of a script | They come back in the page unescaped |
| `/etc/passwd`, `win.ini` or `/proc/version` in place of a path | The server opens files outside the folder that is meant |
| An address at another host in place of one that the answer leads to | A browser goes to whatever site the value names |
| A line break and a header behind it | The header comes back as one of the answer |
| An address at your OAST server, while OAST is on | The server opens the address, or looks up its host |

An app that answers a failed query as it answers no result shows no difference, so
`Nothing reacted` does not say that a value is safe.

A value that reacts is asked again with other signs, and has to react in the same way
each time. What comes back unescaped is seen in one answer. At the end the request goes
out as it is once more, up to eight times after a reaction, and once in between where three
answers in a row are the same new one. Where it gets another answer by then, as from a
server that blocks or signs out the check, the values since are unclear and the check ends.
In a sign-in, a value that the server refuses in another way than before, as with a 403
behind a 401, gets no other sign, and is unclear. So is
one where a 403 is another answer a second later, as from a limit that lets some requests
pass.
A value that reacted is then in
**Findings**, and its line in the dialog opens it. Where the two answers have different
statuses, **Retest** works too, and a later check that finds the fault again puts
**Still there** in the place of what Retest said. A finding is **Gone** only where the
harmless sign gets the captured answer still, or at least half of its text: the session can
be over, or a filter can be in front. A POST is retested once and alone, so its own answer
has to be like that one. `{"code":401,"message":"Login expired","data":[]}` has two of the
three parts of `{"code":0,"message":"ok","data":[]}`, so there **Gone** can be wrong. So can
**Still there** of a POST while the server answers 500 to every request.
**Stop** ends the check, and nothing is written.

An operator counts only where `$zz`, which no database knows, gets another answer, and
`$eq` with a wrong value the same as that value. It goes out only in the name of the user
in a sign-in with a password, by a path such as `/login`, and the finding is High, since an
operator such as `$ne` signs in without the name. In no other request does Sniper try one:
an app that wants a text can drop a filter that is none, and a request that closes one account
closes all of them. To try it elsewhere, write `name[$eq]=bob` in Replay.

A value that looks like a path, such as `invoice.pdf` or `mail/welcome`, or whose name
says so, such as `file`, `lang` or `template`, is tried as one. First `./` and a made-up
folder go in front of the name. Only where the server reads the value as a path does the
check ask for `/etc/passwd`, and first for `win.ini` where a backslash parts folders too:
with `../`, from the root, with `....//`, with `../` encoded once more, and with `file://`.
That is at most 16 requests. Whatever may write, empty or delete the file that it names is
asked for `/proc/version` instead, which nothing can change: each request but a GET, and a
GET with a word such as `delete` or `save`. The text of the file in an answer is a High finding, unless a
folder that does not exist gives it too. Without the file, the dialog says that the value
is read as a path, and nothing is written.

A value is tried as an address elsewhere where the answer in HTTP sends the browser to it:
in the `Location` of a redirect, in `Refresh`, or in a meta refresh. The address has a
made-up name under `example.com`, plain and in up to nine forms that get past a check,
such as `//`, `/\`, `https:` without slashes, and the allowed site in front of `@`.
Sniper reads the answer as a browser does and does not open the address. A redirect to
another site is a Low finding, or a Medium one where people sign in. An address that only
stands in the query of the redirect is none.

Where a header of that answer has the value, such as `Location` or `Set-Cookie`, the value
goes out with a line break and a header with a made-up name behind it: as `%0D%0A`, and
as `%E5%98%8D%E5%98%8A`, two characters that some servers cut down to a line break. It is a
Medium finding when the answer has that header as one of its own.

An address goes out in place of a value that is a URL or a host name, or whose name
says so, such as `url`, `imageUrl` or `webhook`. That is one request, or two where the
name says so and the value is no URL, and one more for the check: it has an address where
no app reads one, so that a filter which opens each address it sees counts for nothing.
Then the check asks
the OAST server for callbacks for 10 seconds. An HTTP callback is a High finding, and a
DNS callback alone a Low one, since a proxy or a mail check looks up hosts too. A redirect
to the address is none, and neither is a call that went through Sniper from this machine,
as from a browser that shows the page. A callback that comes later is in **Capture ▸
OAST**, with the request that caused it. **Retest** cannot check such a finding: choose
**Check inputs…** again. While OAST is off, the dialog says which values were not tried.

Where the page changes by itself, as with a new token each time, what differs between
these requests as they are is left out: in JSON another value of a member, in a page its
pieces, and in the `Location` of what each POST makes its number or ID. `2 values unclear`
means that nothing is written, for example because too little of the page holds still. A 403 or 406 for a sign counts as a filter and not as the app.
`Each request got 401, so nothing can be said` means that the server refused the request
whatever the values were. A 429 or 503 ends the check, and so do three requests in a row
without an answer.

Each request of a POST, PUT, PATCH or DELETE can change data. The dialog says so, and how
often it goes out, before you press **Check**.

```bash
sniper-cli findings check-inputs --request 12 --dry-run
sniper-cli findings check-inputs --request 12 --yes
sniper-cli findings check-inputs --request 14 --can-change --yes
```

### Guessing parameters

An endpoint can take parameters that no page, script or answer shows, such as `debug` or
`include_deleted`. Right-click a GET or HEAD in HTTP history and choose **Check ▸ Guess
parameters…** to look for them. Choose **Query** or **Headers**: the dialog says how many
names go out, and in how many requests. The host has to be in Scope.

For **Query** the names of this session go first: parameters that other endpoints of the
site take, and fields of its JSON answers. Then come some 1,450 that apps often have.
**Headers** has some 100 that servers and frameworks read, such as `X-Forwarded-Host`.
Names that sign in are left out, and so are those that say what to do, such as `delete`.

Many names go out in one request, each with a random value such as
`7-k3f0a9c41b7d2e85`. Where the answer is another one, Sniper halves the group until one
name is left. That name has to do the same five times, with a made-up name beside it
that does nothing. The dialog then says one of two things:

- `include_deleted changes the answer`, or `debug=1 changes the answer`: 32 names of
  flags, such as `debug` and `is_admin`, go out with `1` and with `true` too
- `lang comes back in the page`: its value stands there, so look at how it is escaped

A line opens the request in HTTP history. **Findings** has one Info finding for the
endpoint with all the names, and one for its headers, which a later run replaces. When
nothing is found, nothing is written. Names that do something only together are not named: the result says that
there may be some.

Where a page changes by itself, as with an ad or a list in random order, what changes and
all numbers are left out, and the result says so. If less than half of the page holds
still, only its status is compared. Where a server refuses each name that it does not
know, nothing can be found. A page that repeats its address, or shows all that it was
sent, is no obstacle: a value counts as coming back only when it stands there more often
than that of a made-up name in the same request.

A request for **Headers** has a random name in its address, so no cache keeps the answer
for others. A 429 or 503 ends the run, and so do three requests in a row without an
answer, but for those that find how long an address the server takes. It also ends when
the request as it is gets another page than before, such as that of a filter in front:
the result says how many names were asked for by then. **Stop** ends it too. An app can
keep a name such as `lang` or `per_page` in your session. A request with a password, a PIN
or a code is treated as in Check inputs.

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
`transactions.meta.ndjson` and two `.journal` files. Sniper reads bodies back from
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
`runtime-state.json` in the default data directory, which may not be the one you
started. Pass `--api` when more than one instance is running.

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
