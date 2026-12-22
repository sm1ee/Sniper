# Agent panel

The panel runs the Claude Code or Codex on your computer beside a session. You
ask about the traffic, and it reads History, prepares requests in Replay and
sends the ones you allow.

Install [Claude Code](https://claude.com/claude-code) or
[Codex](https://developers.openai.com/codex/cli) and sign in to it first. The
speech bubble in the top bar opens the panel. With neither program installed
there is no button.

## Asking

The request on screen goes with your message; **×** leaves it out. Enter sends,
Shift+Enter starts a new line. A line such as *Sent GET /orders/1002 200* opens
that request in History.

The model and the effort are under the field. The lists come from the program
itself, and until you choose, it uses what you have set there. A session keeps
one conversation, until you start a new one from **⋯** or quit Sniper.

## What it may send

| Setting | In Scope | No Scope set | Outside Scope |
| --- | --- | --- | --- |
| **Look only** | Never | Never | Never |
| **Ask before sending** (default) | Asks | Asks | Never |
| **Send in Scope** | Sends | Asks | Never |

A request that waits is a card with the address and the request. **Edit** opens
its Replay tab, and **Send** sends what the tab holds then. **Don't ask again**
covers GET and HEAD to that host until you start a new conversation.

Sniper checks this, not the agent, and checks again just before a request goes
out. The agent has seven tools: search History, read a request, read the Service
Map, read Findings, prepare a Replay tab, send it, and add a finding. It has no
shell and no files. **Stop** ends the program's run, and nothing is sent after it.

## What leaves your computer

What the agent reads goes to the company behind its model, under your account
there. Sniper hides the values of cookies, `Authorization` and API key headers,
and numbers them so that the agent can tell whether two requests had the same
one. **URLs and bodies are not changed**, so a token or personal data inside them
is sent.

The provider's rules apply too: a model can refuse security work.
