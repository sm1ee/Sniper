# Using sniper-cli

**English** · [한국어](../ko/guides/cli.md) · [日本語](../ja/guides/cli.md) · [简体中文](../zh-cn/guides/cli.md) · [Español](../es/guides/cli.md)

`sniper-cli` drives a running Sniper over its local HTTP API and prints JSON.
Scripts and coding agents such as Claude Code and Codex use it to work on the
same captured traffic as the desktop app.

## Getting it on PATH

`sniper-cli` ships with the macOS app and the Windows packages, and Homebrew puts
it on `PATH`. Otherwise use **Add to PATH**, offered on first launch and under
**Settings ▸ Runtime ▸ Command line**, or on macOS launch with
`SNIPER_INSTALL_CLI_PATH=1 open -a Sniper`. On macOS, move Sniper.app to
Applications first; registration adds one entry to your zsh profile and to an
existing `~/.bash_profile` or `~/.bashrc`. On Windows it adds the app folder to
your user PATH; before you move a portable folder, read
[Windows PATH ownership](../../packaging/windows/README.md#cli-and-headless-mode).
Open a new terminal afterwards.

## Everyday commands

```bash
sniper-cli session list
sniper-cli --output compact capture http list --limit 10
sniper-cli --output compact capture http search --value access_token
sniper-cli --output compact capture http get --id <id> --source src/api/orders.ts
sniper-cli capture browser open --yes
sniper-cli capture http import traffic.har --dry-run
sniper-cli capture http import openapi.yaml --base https://example.com/api --dry-run
sniper-cli capture http export 128 131 --out orders.har
sniper-cli capture http replay --id <id> --dry-run
sniper-cli capture http replay --id <id> --yes
sniper-cli scope set-scope --pattern '*.example.com' --yes
sniper-cli scope set-scope --block-out-of-scope true --yes
sniper-cli fuzzer set-template --request-file request.txt --yes
sniper-cli fuzzer set-payloads --file payloads.txt --yes
sniper-cli fuzzer run --yes
sniper-cli findings list --limit 20
sniper-cli findings get --id <finding-uuid>
sniper-cli findings count
sniper-cli findings report <finding-uuid> <finding-uuid>
sniper-cli findings add --record <id or number> --title 'Any order can be read' --severity high --detail 'No owner check.' --yes
sniper-cli findings retest --id <finding-uuid> --yes
sniper-cli findings edit --id <finding-uuid> --severity low --note 'Only staff can reach this page.' --yes
sniper-cli findings hide --id <finding-uuid> --yes
sniper-cli event-log list --limit 20
sniper-cli --output compact tcp list --contains PING
```

`capture http replay` opens the request in a Replay tab and sends nothing;
`replay send` sends it. In a Fuzzer template, `§` stands on both sides of what
the payloads replace.

The TCP and UDP relay is under `sniper-cli tcp`; see the
[TCP and UDP relay guide](tcp-relay.md).

## Block out-of-scope requests

`scope set-scope --block-out-of-scope true` is the switch **Block out-of-scope
requests** on the Scope screen. It is off by default, belongs to one
session, and blocks nothing while no Scope is set.

While it is on, the session connects to no host outside its Scope, whoever
asks: a browser on the proxy, Replay, the Fuzzer, a scan, Recon or a TCP or UDP
relay. Hosts listed under **Out of scope** count too. Scope is by host, so a pattern with a
path covers the whole host.

- A blocked request is answered with 403 and the reason. The first one to a
  host is listed in HTTP.
- A blocked tunnel, which has no request to list, is in the Logger.
- What counts is the server a request goes to. A `Host` that Intercept, Replay
  or a Replace rule changed does not move it, and is refused only for a host under
  **Out of scope**.
- Connections that were open when the switch turned on stay open.
- An OAST server, Recon's public archives and template downloads are not
  targets, and the switch does not stop them.

## A proxy port for each session

The proxy listener records into one session, the active one. To capture into
several sessions at once, such as one for each agent or account, give each
session a port of its own.

```bash
sniper-cli session create --name 'agent-a' --no-activate --yes
sniper-cli session port open --id <session-uuid> --yes
curl -x http://127.0.0.1:18081 https://example.com/
sniper-cli capture browser open --session-id <session-uuid> --agent --yes
sniper-cli --output compact capture http list --session-id <session-uuid> --limit 10
sniper-cli session port list
sniper-cli session port close --id <session-uuid> --yes
```

- `--no-activate` creates the session and leaves the proxy listener recording
  where it is.
- `session port open` prints `proxy_addr`. Everything sent through that address
  is recorded into the session, whichever session is active.
- A session keeps its port number until it is deleted, and no other session
  gets it. Numbers start at 18081. A port is on `127.0.0.1` only.
- No port is open after Sniper restarts. Open it again and it has the same
  number. At most 16 are open at once.
- The active session has the proxy listener and gets no port. A session with an
  open port is not switched to or deleted: close its port first. `session
  switch` and `session delete` then answer 409 with that reason.
- `capture browser open --session-id` opens a browser for the session: through
  its port, which it opens if it is closed, and on a browser profile no other
  session shares. Aside is not opened that way, because its command cannot be
  pointed at one window.
- `session port list` says for each session whether a browser Sniper opened
  is sending to it and still runs (`browser`). That is a browser wired to the
  port the session receives from: the proxy listener's for the active session,
  or the session's own. The UI's session list shows it as a globe before the
  port. A browser a person pointed at the proxy by hand is not known.
- `session port list` also lists the TCP and UDP relay listeners each session
  has on (`tcp`): the local port, the target, and whether it runs. A session
  runs its listeners while it receives. `tcp listeners add --session-id
  <session-uuid>` opens the session's port when it is closed, and closing the
  port stops the session's listeners.
- Name the session on every command with `--session-id <session-uuid>`.
- A session is written while work runs in it. A Replay in flight no longer
  makes a note, a workspace save or a second Replay in the same session answer
  409, whether or not the session is active.
- `session switch` moves the proxy listener and nothing else. It waits for, and
  with `--force` cuts, the work of the session it leaves. Work started over the
  API in the session it moves to goes on.
- The UI shows a session without switching to it. Its "Record :8080 here" is
  `session switch`, and its "Open a port" is `session port open`.
- A session says who made it. The CLI names the agent that runs it (Claude
  Code, Codex, or `SNIPER_ACTOR`), and the UI's session list shows that before
  the session's name: a glyph for Claude and for Codex, the name for any
  other. A session made with no agent shows nothing.
- The session list gathers sessions into groups: from a session's menu ("Move
  to …", "New group…"), from "New group" above the list, or by dragging a
  session onto a group. A group's `+` makes a session in it. A session in no
  group is listed under "Default", which is the list's name for none; for the
  CLI, too, a group of that name is none. For the CLI a group is the sessions
  that carry its name, so the last one out ends it. The list also keeps a group
  that was made or dragged there while no session is in it.
- The order of sessions and of groups, the pinned sessions, the list's sort,
  what a row shows under its name and the list's width are kept for the UI
  and are nothing the CLI reads.

```bash
sniper-cli session create --name 'agent-a' --no-activate --group 'example.com' --yes
sniper-cli session group set --id <session-uuid> --name 'example.com' --yes
sniper-cli session group clear --id <session-uuid> --yes
sniper-cli session group rename --from 'example.com' --to 'example.com prod' --yes
sniper-cli --output compact session group list
```

- `session group list` prints each session's `group` and `created_by`.
  `session list` keeps the fields it had.
- `session group rename` moves every session of the group in one write. A
  group that has the new name already takes them in.

## Replace rules and scripts

```bash
sniper-cli --output compact capture auto-replace list --summary
sniper-cli capture auto-replace test --script sign.js --id 128
sniper-cli capture auto-replace add-script sign.js --host api.example.com --used-in proxy,replay --yes
sniper-cli capture auto-replace test --rule sign --id 128 --place replay
sniper-cli capture auto-replace set --file rules.json --dry-run
```

`list` prints the rules in full, as `set` takes them: `set` replaces the whole list.
`list --summary` has one short row for each, with its name, where it is used,
whether it is on, and the first line of a script.

`add-script` puts in a JavaScript file as a rule, at the end of the list, and leaves
the other rules alone. Its name is `--name`, or that of the file. Where a script has
that name already, it gets the new code: what you leave out stays as it was, and it is
on unless you say `--off`. A new one is used in the proxy, Replay and the Fuzzer, and
not in the checks unless `--used-in` says so. With `-` the code comes from stdin.

`test` runs one rule on a captured request and its answer, and shows both before and
after. It sends nothing and saves nothing. The rule is a saved one (`--rule`), a script
(`--script`) or a rule as JSON (`--file`).

An error names the line of the script. In a capture, the `notes` of the row say which
rule changed it, which script failed and why, and which one did not run on an answer
that was passed on as it arrived. What a script can do is in
[Debugging HTTP with Sniper](http-debugging.md#a-rule-as-a-script).

## Reads, writes and the manifest

Operations marked `side_effect: "write"` in `sniper-cli manifest` need
`--dry-run` to preview them or `--yes` to apply them. Subcommands print the API's
raw JSON. `call` runs any manifest operation by name and wraps its result in an
envelope; the result is in `data`. `--output compact` prints one-line JSON.

```bash
sniper-cli manifest
sniper-cli schema input replay.send
sniper-cli examples capture.http.list
sniper-cli --output compact call capture.http.list --input '{"limit":20,"page":true}'
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --dry-run
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --yes
printf "%s" "$OAST_TOKEN" | sniper-cli capture oast configure --provider custom --url https://oast.example --token-stdin --yes
```

`replay list` prints the whole workspace, each tab with its request and its answers.
`replay list --summary` prints a short row for each tab instead: its ID, label, group,
who opened it, method, URL, last status and number of sends.

The window and other commands save the workspace too, with its Replay tabs.
`replay send` and `fuzzer run` try again when one of them did, and fail with
`WORKSPACE_CONFLICT` only when their own tab or draft changed; nothing was sent then.
When the request or the attack went out and the workspace could not be saved, the code
is `PARTIAL_APPLY` and the answer is in `error.details.record` (`error.details.attack`
with `--async`). Do not send it again for that.

## Findings and the event log

The `findings` and `event-log` commands but `findings add`, `retest`, `check-inputs`,
`guess-parameters`, `edit`, `hide` and `unhide` are reads and need no `--yes`. They read the active session, or another one with
`--session-id <uuid>` without switching to it; `call` returns the ID it used in `meta.session_id`. Lists return the
newest 100 entries by default, `--limit` must be positive, and there is no
paging. `findings get` returns evidence as captured, unredacted, so review it
before you give it to an agent or save it.

`findings report` prints findings in Markdown, as **Copy report** in
[Findings](http-debugging.md#findings-in-the-history) copies them. Values whose name says
that they sign in are replaced with `[hidden]`, and the body of a file, a secret or an
error is left out.

`findings add` writes a finding of your own for a captured request, as **Add finding…**
in the menu of a request does. `--control` names a captured request where the bug must
not show, and each `--shows` a part of the response that tells the two apart:

```bash
sniper-cli findings add --record 14 --title 'Any order can be read' --severity high \
  --detail 'Another account gets the order.' --control 12 \
  --shows '{"status":200}' --shows '{"text":"\"owner\":\"bob\""}' --yes
```

`text` is a text of the body, and `{"header":{"name":"Location","value":"…"}}` one of a
header. It sends nothing. For a request that a sequence sent behind another one leave
`--control` out: the finding has the steps before it, and `findings retest` runs that
sequence again. Findings lists it under **You**, or under **Agent** where an
agent drives `sniper-cli`.

`findings retest` sends the requests of a finding again and prints what came of it:
`result` is `still_there`, `not_reproduced`, `gone`, `control_same` or `signed_out`,
and `says` the same in words. `sent` counts all the requests that went out, and
`--dry-run` says how many can. It works for a finding with a
[control](../integrations/agent-panel.md#checking-a-finding), and for one with
[steps](http-debugging.md#a-finding-that-needs-several-requests), which is never `gone`.
One whose request, or a step before it, can change something, such as a POST, needs
`--once`, and each request then goes out once.

The checks in the menu of a request have commands too. The links say what each one sends
and what its results mean. Where an answer has `says`, that is the result in words, and
`finding` is one that the check wrote:

- [`findings check-inputs`](http-debugging.md#checking-the-values-of-a-request) needs
  `--can-change` for a request that can change data, such as a POST. Each of `values` has
  `came`: `reacts`, `nothing` or `unclear`. `tries` and `addresses` say what else goes out,
  what a password in it risks and what is not tried.
- [`findings guess-parameters`](http-debugging.md#guessing-parameters): `values` has the
  names that did something, and `came` is `changes`, `comes_back` or `unclear`.
  `from_the_cache` is the row where a cache gave the value of a header to others.
- [`access check`](http-debugging.md#checking-who-else-gets-the-same) and
  [`access around`](http-debugging.md#trying-ways-around-a-403): `--dry-run` counts what
  they send.
- [`access other-site`](http-debugging.md#trying-a-request-as-another-site) and
  [`access token`](http-debugging.md#checking-the-token-of-a-request): `came` is `found`,
  `not_found` or `unclear`, and `shown_by` the request that shows it. For a write, `asks` is
  how often OPTIONS goes out, and `--ask-only` leaves the write itself out.
- [`access change --as-another-site`](http-debugging.md#as-another-site) has no `says` and
  writes no finding. `goes` of `--dry-run` says how the write goes and what stays behind,
  and `went` how it went. `verdict` is `sent`, and `why` and `changes` say what came of it.

`findings edit` changes the `--severity` of a finding and its `--note`, and the `--title`
of one that somebody added. What you leave out stays, and an empty note takes the note
away. `findings get` has what it was in `original`.

`findings hide` takes a finding out of the list and the count, and no rescan brings
it back. `findings list --hidden` lists those, and `findings unhide` puts one back.

## Agent skills

```bash
sniper-cli skills install --all --dry-run
sniper-cli skills install --all --yes
```

This installs the `sniper-operator` skill for Claude Code and Codex.
`sniper-cli skills status --all` shows whether the installed copies match this
build. Each launch of the desktop app overwrites the copies in the default
folders (`~/.claude/skills` and `~/.codex/skills`, or `$CLAUDE_HOME/skills` and
`$CODEX_HOME/skills` when set), so edits there do not last. A copy installed
with `--claude-dir` or `--codex-dir` is left alone. OpenCode reads the Claude
Code skill (see the [Claude Code guide](../integrations/claude-code.md#opencode)).

## Contracts

- [Recon endpoint discovery](../integrations/recon.md): read, start and stop discovery jobs, with explicit target and service consent.
- [Nuclei templates](../integrations/nuclei-templates.md): the template library, passive templates, manual and auto scans.
- [Service Map](../integrations/service-map.md): the passive map of captured origins and what `scope service-map` returns.
- [Passive scanner configuration](../integrations/passive-scanner.md): turn built-in checks on or off and manage custom rules.
- [Saved configuration edits](../integrations/saved-configuration-edits.md): change a saved intercept rule or a Replay tab's label.
- [Saved Replay tabs](../integrations/saved-replay-tabs.md): close, duplicate and pin saved HTTP Replay tabs.
- [Saved data v1](../integrations/saved-data-v1.md): opt-in `saved.v1.*` operations with durable mutation receipts.
- [HTTP history retention](../integrations/http-history-retention.md): automatic cleanup, off by default; when on, it permanently deletes the oldest unprotected rows.
- [Observed socket peer capture](../integrations/observed-socket-peer.md): off by default; when on, record the socket peer of future responses, which may be a proxy or CDN.
