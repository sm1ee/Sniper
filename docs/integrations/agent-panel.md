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

The model and the effort are under the field. The model's button lists both
programs with their models, and typing searches them all. The lists come from the
programs themselves: a model that is missing there comes with an update of the
program (`claude update`). Until you choose, it uses what you have set in the
program. A session keeps one conversation, until you start a new one from **⋯**
or quit Sniper.

**Fast**, in the effort menu, is the program's own fast mode: quicker answers
that cost more or use up your limits sooner. It is there only for a model that
has it, and **Medium · Fast** on the button says that it is on. It is on when you
choose it for a session, or when you have it on in the program, and other
sessions do not take it over. When Claude Code cannot answer fast, because of
your plan for one, the panel says so and the answer comes at standard speed.

## What it may send

| Setting | In Scope | No Scope set | Outside Scope |
| --- | --- | --- | --- |
| **Look only** | Never | Never | Never |
| **Ask before sending** (default) | Asks | Asks | Never |
| **Send in Scope** | Sends | Asks | Never |

A request that waits is a card with the address and the request. **Edit** opens
its Replay tab, and **Send** sends what the tab holds then. **Don't ask again**
covers GET and HEAD to the host it names until you start a new conversation. If
the request in Replay is not the one the card showed, nothing is sent and the
card stays.

Sniper checks this, not the agent, and checks again just before a request goes
out. A request to Sniper itself is never sent, and neither is one that a Match &
Replace rule would send to another host. The agent has seven tools: search
History, read a request, read the Service Map, read Findings, prepare a Replay
tab, send it, and add a finding. It has no shell and no files. **Stop** ends the
program's run, and nothing is sent after it.

## What leaves your computer

What the agent reads goes to the company behind its model, under your account
there. Sniper hides the values of cookies, `Authorization` and API key headers,
also where a URL or a body has them, and numbers them so that the agent can tell
whether two requests had the same one.

**The rest of a URL or a body is sent as it is**, personal data included. So is a
token that no header in the session has carried, that is shorter than 16
characters, or that is written another way, such as percent-encoded.

The provider's rules apply too: a model can refuse security work. If your OpenAI
account has Daybreak and it is on in Codex, the models that it covers show it
beside their name, and Sniper asks for it when you use one. Claude Code does not
tell Sniper whether your account is in the Cyber Verification Program.
