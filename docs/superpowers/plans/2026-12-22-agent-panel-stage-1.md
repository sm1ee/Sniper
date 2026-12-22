# Agent panel, stage 1: an agent beside the session, with approval

> Steps use checkbox (`- [ ]`) syntax for tracking. One commit for each task.

**Goal:** A panel at the right of the window where the person talks with the
agent they have installed (Claude Code or Codex) about the session on screen.
The agent reads the session and makes Replay tabs. A request leaves only as the
panel's mode, Scope and the person allow.

**Architecture:** Sniper starts the agent's own program as a child process, in
that program's own JSON format, with `sniper-cli mcp` as its only tools.
`sniper-cli mcp` reuses the CLI's reads and Replay tabs. The server
(`src/agent.rs`) holds the conversation, the limits and the approval, so they
are the same for every agent. The panel is fed by one more event on
`/api/events`.

**Not ACP.** The protocol has no field that takes an agent's own shell away,
and Claude Code and Codex each need an adapter for it. It is the way to add the
other agents later: one more dialect in `src/agent/run.rs`.

## Global constraints

- The agent has Sniper's tools and no others. Claude Code: `--tools ""`,
  `--strict-mcp-config`, `--setting-sources ""`. Codex: the shell, web, browser
  and app features off, the user's own MCP servers off, sandbox `read-only`,
  approvals `never`. A run whose agent lists or uses another tool is ended.
- One agent per session. Its conversation lives in memory, and nothing of it is
  written to disk by Sniper or by the agent (`--no-session-persistence`,
  `ephemeral`).
- Modes: `look` "Look only", `ask` "Ask before sending" (default), `scope`
  "Send in Scope". A host outside Scope gets nothing in any mode. With no Scope
  set every send is asked, except GET and HEAD to a host the person said not to
  ask about again.
- One send per approval. An approval names the tab, and what is sent is that
  tab as it is when the person presses Send.
- Values of cookies and sign-in headers are hidden from the agent. It names a
  captured request and what to change; Sniper fills in the rest.
- A tool answer stays under 50,000 characters: Claude Code writes a longer one
  to a file.
- An approval can wait for an hour: `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT=0`, and
  Codex's `tool_timeout_sec`.
- The agent's text and captured text are drawn as text: no HTML, no links, no
  images.
- Models and efforts come from the installed program, never from a list in
  Sniper. The last choice is a UI setting.
- An app opened from Finder has no shell `PATH`: the login shell is asked for
  its environment once, when the panel is first used.
- No new dependency. Fixtures use `example.com`. No test starts a real agent.

## Review focus

1. The person changes the tab, Scope or the mode while the card waits: what is
   sent is what the tab holds then, and only if the new Scope and mode allow it.
2. Stop, a new conversation, a deleted session, a quit app, an agent that dies:
   the card is closed, the token ends, no process stays.
3. An agent that starts with a shell, or text in a captured page that asks for
   one: nothing runs.
4. The agent saves a tab while the person types in another one: neither loses
   anything.
5. Korean input: Enter that ends a composition does not send.

---

### T1: The conversation, its limits and the approval

**Files:** create `src/agent.rs`; modify `src/lib.rs`, `src/state.rs`,
`src/api.rs`, `src/proxy.rs`, `src/model.rs`, `src/service_map.rs`.

**Produces:**
- `Agents` in `AppState` (`state.agents`): `mode`, `ask`, `answer`,
  `take_grant`, `step`, `stop`, `end_session`, `subscribe`, `changes_since`.
- `decide(mode, in_scope, scope_set, no_ask) -> Decision { Send, Ask, Refuse }`.
- `POST /api/agent/{ask,step}` for the run (header `x-sniper-agent`), and
  `/api/agent/{settings,answer,stop,new}` for the window.
- `x-sniper-agent-grant` on `POST /api/replay/send`; `SentFrom::Agent`.

- [x] Tests: the table of `decide`; a grant is good once, for its session, and
  not after the mode or Scope forbids it; Stop answers a waiting card and ends
  the token; a caller that goes away closes its card; a send by the agent is in
  the event log and on the row under its name.

### T2: `sniper-cli mcp`

**Files:** create `src/bin/sniper-cli/mcp.rs`; modify `src/bin/sniper-cli.rs`,
`src/api.rs` (`POST /api/findings`), `src/scanner.rs`.

**Tools:** `history_search`, `request_read`, `service_map`, `findings_read`,
`replay_open`, `replay_send`, `finding_add`.

- [x] Tests: cookie and sign-in values never appear in `request_read`, names and
  flags do; `replay_open` from a captured request keeps its sign-in and changes
  only what is named, and refuses a value that is still hidden; a long body is
  cut and can be read on; two calls run side by side; a finding the agent wrote
  survives a rescan.

### T3: Running Claude Code and Codex

**Files:** create `src/agent/run.rs`; modify `src/agent.rs`, `src/api.rs`,
`src/ui_settings.rs`.

**Produces:** `GET /api/agent` (installed agents, each with its models, their
effort levels and defaults), `POST /api/agent/message`, `POST /api/agent/choice`
(agent, model, effort); `Dialect` with `Claude` and `Codex`.

**Lists, as Paseo (Apache-2.0, `docs/providers.md`) keeps them:**
- The installed program gives the list; Sniper has no list of its own. Claude
  Code answers `initialize`, Codex `model/list` (in pages) and `config/read`.
- The default is what the person set for that program: Claude's `default` row,
  Codex's `model` and `model_reasoning_effort`, else its `isDefault` row.
- Effort levels belong to a model. A level the next model lacks falls back to
  that model's default.
- A list is kept and read again when it is older than 30 minutes and the panel
  asks. A read that fails keeps the last list. A saved choice that is not in the
  list stays and is shown by its id.
- The question runs in `<data dir>/agent`, an empty folder of its own, as a run
  does: the person's settings count, and their hooks, MCP servers, CLAUDE.md
  files and memory do not. No session is kept.

**Ending a process:** close its input and let it leave, up to 60 s, then kill.
Claude Code may be renewing its sign-in; killed then, it leaves a token on disk
that no longer works and the person is signed out (Paseo #9314). Stop first asks
the agent to interrupt its turn; its token is dead at once, so nothing it still
does reaches Sniper.

**Model and effort** change in the running process: Claude `set_model` and
`apply_flag_settings {effortLevel}`, Codex on each `turn/start`. Another agent
is a new process, told what was said before.

- [x] Tests, with small scripts in place of the agents: text arrives as it is
  written; the end of a turn; an error is shown as the agent says it; another
  tool ends the run; Stop ends the turn within a second and does not kill; a
  message after Stop starts a new process that is told what was said before; an
  idle process ends; a failed list keeps the last one; Codex pages; a level the
  next model lacks.

### T4: The panel

**Files:** create `web/agent.js`; modify `web/index.html`, `web/styles.css`,
`web/app.js`, `src/api.rs` (serve the file).

Two controls under the input: the model, whose menu lists each installed agent
with its models, and the effort levels of that model. An agent whose list is being read says so; one whose list
failed says why and can still be used with its default.

- [x] Tests: items are updated by id; a new conversation clears them; Enter
  sends, Shift+Enter and a composition do not; Send saves the tab before it
  answers; markup in an answer stays text; the picker lists what the server
  gave, and names a choice that is not in the list.

### T5: Documents, runtime checks, review

- [ ] README, `docs/architecture.md`, the table in AGENTS.md.
- [ ] Runtime, both agents, on an isolated instance and a toy shop: the hole is
  found from the panel; a send outside Scope is refused; Stop within a second;
  the tool list holds no shell. Then the panel in WKWebView.
- [ ] Code review; the whole suite.
