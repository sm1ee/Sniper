# Agent panel

<!-- {% raw %} so that Pages shows two braces as they are -->

The panel runs a coding agent that is on your computer beside a session. You ask
about the traffic or say what to do, and it reads HTTP, sends the requests you
allow and uses the rest of Sniper for you.

Install one of these and sign in to it first:

- [Claude Code](https://claude.com/claude-code)
- [Codex](https://developers.openai.com/codex/cli)
- [OMP](https://omp.sh)
- [OpenCode](https://opencode.ai)

The speech bubble in the top bar opens the panel. With none of them installed
there is no button.

## Asking

An empty conversation lists things to ask for that fit what is on screen. A press
writes one in the field; add to it, and Enter sends it. The answer comes in the
language you have typed in, or in your system's if you have typed nothing yet.

The request on screen goes with your message; **×** leaves it out. **Ask agent** in
the menu of a request or a Replay tab opens the panel beside it. Enter sends,
Shift+Enter starts a new line. In an empty field, ↑ brings back what you wrote
before. A line such as *Sent GET /orders/1002 200* opens
that request in HTTP, as does its number in an answer, such as **#12**, and
*Changed Scope* opens Scope.

Paste an image or a text file, or drop it on the panel, to send it with words or
without. **Add file** in **⋯** opens one instead, for a Linux window where a paste
gives nothing. Cells copied from a spreadsheet are pasted as text. A message takes
five in all.

An image is a PNG, JPEG, GIF or WebP, and Sniper makes a large one smaller first; of a
moving one that leaves the first picture. A click shows an image large, and a right
click there copies it. If the model takes no images, as Codex and OMP tell Sniper,
the panel says so and the message stays in the field.

A text file, such as a log, a HAR file or source code, has 2 MB at most. Sniper goes by
what is in it and not by its ending. The agent is told its name and size, and reads
the parts that it needs. PDF, Word and archives are not taken.

The agent can show images too: a drawing it makes, such as the steps of a sign-in,
and the picture that a response in HTTP is. A drawing is made of plain shapes,
lines and text. One that is made of more, or is very long, stays code.

Ask for a file, such as a report in Markdown, a table in CSV or a page in HTML, and it
is a line in the conversation. Click it to look at it, and **Save** puts it on your
computer as the agent wrote it. A page is drawn without its scripts, and nothing in it
sends a request there. Once you have saved it and open it in a browser, it is a page
like any other. The agent makes text files of 2 MB at most, 50 in a conversation, and
none that is a program, such as `.command` or `.exe`. A script it can make, such as
`.js` or `.py`: read it before you open it, as Windows runs a `.js` file on a double
click.

You can write while the agent works. It reads that at its next step, and the
message is dim until then. OMP and OpenCode cannot take a message in between, so
they stop what they are at and go on with yours. A card that waits is skipped.
Esc in the field, or the square button, stops the agent. Under a finished answer
is a button that copies it, and how long it took.

What the agent does is a line each. Once it says something, asks or is done, those
lines become one, such as **Read 4 requests, searched 2 times**. Click it to see them.
**Keep steps open** in the panel's ⋯ menu leaves them all in view.

Under an error, **Try again** sends your last message once more, about the same
request. What the agent sent before the error it can send again.

While a card waits and nothing is typed, Enter presses its main button and Esc
skips it. When you have scrolled up, **Waiting for you** above the field goes to
the card. Enter goes there too, and answers the card once you see it.

Agents work in several sessions at the same time. The list of sessions shows where
one works, where one is done, and with a number where one waits for you. When that
happens while you are in another app, Sniper's Dock icon bounces once.

The model and the effort are under the field. The model's button lists the
programs with their models, and typing searches them all. The lists come from the
programs themselves: a model that is missing there comes with an update of the
program (`claude update`). The arrow beside the search reads the lists again, for
when you have signed in or changed a setting in a program. Until you choose, it
uses what you have set in the program.

**⋯** starts a new conversation. The one before it is kept, and **Previous
conversation** goes back to it: the two change places. An older one is gone.

**Fast**, in the effort menu, is the program's own fast mode: quicker answers
that cost more or use up your limits sooner. It is there only for a model that
has it, and **Medium · Fast** on the button says that it is on. It is on when you
choose it for a session, or when you have it on in the program, and other
sessions do not take it over. When Claude Code cannot answer fast, because of
your plan for one, the panel says so and the answer comes at standard speed.

**Subagents**, in the menu above the conversation, lets Claude Code give parts of
the work to helpers that work at the same time. They have the same tools and the
same limits, and use up your plan sooner. It is off until you turn it on for a
session. The other programs have no such switch.

## What it can do

| You say | It does |
| --- | --- |
| Put shop.example.com in Scope | Shows a card with the new line, and changes Scope when you press **Apply** |
| Show me the login request | Goes to it in HTTP. It can go to every screen |
| Where does this cart ID come from? | Finds the requests that have it, and the first of them |
| Where does the page listen for messages from other windows? | Searches the JavaScript in HTTP, and reads what stands around each place |
| What differs between the answers to #12 and #15? | Reads only what changed, not both responses |
| Open shop.example.com and put a shirt in the cart | Opens a browser, reads the page, and clicks and types in it, after a card for each round |
| Make a sequence of the login and the order | Saves both requests, with the token taken from the first response |
| Try order numbers 1000 to 1050 | Runs them in the Fuzzer, after a card, and reads the results |
| Write up the open redirect for HackerOne | Reads the report of the finding, without the values whose name says that they sign in, and gives it to you |
| Hold requests to /pay | Adds an Intercept rule and turns Intercept on, after a card for each |

Replace, WebSocket messages, TCP, OAST, scans, Recon, sessions and the upstream
proxy work the same way.

A change waits on a card that says what will be different. Some cards have **Don't
ask again**, which covers that kind of change until you start a new conversation.
What sends nothing and can be put back needs no card: a new sequence, a color or a
note on a request that has none, a Replay tab, a finding. **Look only** lets the
agent do that too, and make a file. It sends nothing and changes nothing that waits on a card.
To hide a finding always waits on one, and **Never ask** leaves that to you.

The agent sees no file on your computer but those you send it. It cannot delete
Findings, install templates, or work in another session. For those it tells you that
you can, in the app.

## Checking a finding

With a finding the agent can name a control, the same request to the same host
where the bug must not show, and what shows the bug in a response: a status, a text
of the body or a header, up to three of them. Sniper compares the two captured
responses with that at once, and refuses the finding when it does not tell them apart.

Then Sniper itself sends the attack three times and the control once, after one
card, and judges the answers. The agent has no say in it. The finding shows what
came of it:

| It says | It means |
| --- | --- |
| Reproduced 3 of 3 | Each time, the attack showed what the finding names, and the control did not |
| Reproduced 1 of 3 | Not each time |
| Reproduced 0 of 3 | It did not show, and no check before has shown it each time either |
| The control gives the same | What the finding names shows without the bug too, so it does not show the bug |
| Still there | A later check showed it again. **Still there, 1 of 3**: not each time |
| Gone (403) | It showed before, and no longer does. The number is the status of the answer: 403 can be the repair, and also a CSRF token of the request that ran out |
| Signed out | The server answered as for nobody: a 401, or its page to sign in on. Where Check inputs found a redirect to another site, this is **Gone** while the control is answered still: look where `Location` leads, as only the address elsewhere can need a session |
| Not checked | The card was skipped, or the server was busy or could not be reached |

Point at the line to see which request the control is. Press it to see the two
responses with what differs marked, and again for the request.

**Retest** sends the requests once more, a day or a release later. A request that was
signed in with a sign-in you saved goes out with its newest values, and the line says
as whom. So check a finding by hand that says an old session still
works, once you have updated its sign-in.

An answer that is about the server and not about the finding changes nothing: the
server is busy or down, or the attack no longer shows the bug and the control is not
answered as when it was captured: another status or type of content, an error or a page
to sign in on, which can come with 200 too. **Retest** says so, and the finding keeps
its last result.

Only a request whose method changes nothing, such as GET, is sent like this. The
agent cannot send any other again. **Retest** can, once, without the control, after
it has asked you.

A finding of a rule has no such line and no **Retest**, and neither has one that the
agent wrote without a control. The requests of a checked finding stay in HTTP
when its limit takes older ones. **Clear history** takes them too.

## Using a browser

The agent can use a browser that Sniper opens: go to an address, click, type,
choose, press keys, scroll and change tabs. It takes your default browser if that
is ego lite, Chrome, Edge, Brave or Chromium. Aside and BrowserOS neo cannot be used
this way, so it takes another one that is installed and says so. What the pages
request is in HTTP, as always.

It sees a page as text: headings, links, buttons, and fields with what is in them.
Of a password field it sees only how long the text is.

**The browser's sign-ins are used.** What the agent does there, it does as you. A
card says what a round does, such as *Click “Sign in” on shop.example.com?*, and
takes the names from the page, not from the agent. When a page goes on to another
site the round stops, and going on there is a new card. If the page or the name has
changed by the time you answer, nothing is done.

For a sign-in, a CAPTCHA or a code, the agent gives you the browser and says what to
do. It leaves the browser alone until you write to it again.

- It cannot take screenshots, choose a file to upload, or see or use what another
  site shows in a frame of the page, such as a card form. In ego lite it does not
  see into frames at all.
- A download that it starts goes where your browser puts one. In ego lite the agent
  is not told of it.
- It does not reload a page that came from a form, which could send the form again.
- A request that Intercept holds keeps its page waiting. The agent is told that no
  answer has come, and not to do the step again.
- A dialog that is open before a step does something is yours to answer. One that a
  step brings up is closed with Cancel, unless the card says that it answers OK.
- It never closes a tab of yours, and opens an address in a tab of its own.
- A page can send requests by itself, to any host. **Block requests outside Scope**
  in Scope stops those too.
- Chrome, Edge, Brave and Chromium open with a port for this. While such a browser is
  open, programs on your computer can control it. The card for opening one says so.
- If one of them is open already and Sniper cannot control it, the agent asks you to
  quit it first. On macOS, closing its window is not enough.

## What it may send

Choose it beside the send button.

| Setting | In Scope | No Scope set | Outside Scope |
| --- | --- | --- | --- |
| **Look only** | Never | Never | Never |
| **Ask before sending** (default) | Asks | Asks | Never |
| **Send in Scope** | Sends | Asks | Never |
| **Ask when risky** | Sends | Sends | Never |
| **Never ask** | Sends | Sends | Never |

A request that waits is a card with the address and the request. **Edit** opens
its Replay tab, and **Send** sends what the tab holds then. **Don't ask again**
covers GET and HEAD to the host it names until you start a new conversation. If
the request in Replay is not the one the card showed, nothing is sent and the
card stays. The agent cannot change the tab while its card waits.

Sniper checks this, not the agent, and checks again just before a request goes
out. A request to Sniper itself is never sent, and neither is one whose `Host` a
Replace rule would change. The same goes for the requests of the
Fuzzer, a sequence, a scan and Recon, and for TCP data that the agent sends or
changes: all of them have to go where the agent may send. In the browser that is the
address it goes to, the site of the page it uses, and where a link leads that a click
or a key would open. A scan, Recon, a check of access and opening a browser show a
card in **Send in Scope** too. So does a link in ego lite that does not say where it
leads, and if it leads to another site it is not opened. The card of a check of access
names the hosts, the accounts and how many requests go out in all. Through a cache it
says how many at most, and that they leave copies of the pages there.
The card of a check of a change shows the write, whom it goes out as, and the GET that
tells whether it took effect. The card for ways around a 403 shows the refused request
and how many requests go out at most, and so does the card for a request as another
site. The card for a check of inputs shows the request,
the names of its values and the most requests. The agent can check a GET or HEAD alone.
The card for guessed parameters shows the request, how many names, and the most requests.
Where a form of the page sends to is not looked at, nor what the page sends by itself:
**Block requests outside Scope** stops both.

**Look only** still lets it read the page that is open, scroll in it and give you
the browser.

A TCP or UDP listener passes on what it gets, so its port counts as Sniper itself.
The target of a listener that the agent adds or changes has to be one that it may
send to, and an upstream proxy or an OAST server that it sets cannot be Sniper. TCP data of the agent's
own to a server on this machine shows a card in every mode, and is refused in
**Never ask**: that server could be a proxy, which goes where the data says.
The same goes for a request whose body can hold a second one, to any server. Where an
upstream proxy would read it, or the session blocks what is outside Scope, only you
can send it.

**Stop** ends the program's run, and with it the attack, the scan, the check of
access, the Recon job, the sequence or the TCP replay that it started. **Look only**
ends those too. What you started yourself goes on.

**Ask when risky** shows no card for a send, a scan or most changes.
With no Scope set, the agent can send to any host. A card still comes for what
moves traffic to another place, and for what deletes or hides: a page the agent
reads could try to talk it into that.

- Scope, the upstream proxy, Replace rules, TCP listeners and the OAST server
- Deleting requests, sessions, rules or sequences, and how many requests HTTP
  keeps
- Changing a saved sequence, or the note or color of a request, and closing a
  Replay tab
- Hiding a finding
- A check of a change, which sends a write as another account
- Trying ways around a 401 or 403, trying a request as another site, and checking
  the token of a request
- Checking the inputs of a request, and guessing its parameters
- Which session the proxy records into
- Auto scan, and a scan on urlscan.io, which others can see

**Never ask** shows no card for these either. The agent can change Scope then, and
so what it may send. Use it with targets you trust. Hiding a finding is refused
there, and so is a Replace rule that replaces anything.

## From another agent

Claude Code in a terminal, or any agent outside Sniper, can give work to the one
in the panel and read its answer:

```bash
sniper-cli agent send 'Sign in to shop.example.com and say which request sets the cookie' --wait --yes
sniper-cli agent read --after <id> --wait
sniper-cli agent file
sniper-cli agent file report.md --output-file report.md
sniper-cli agent stop --yes
```

`send` prints JSON: the `status`, the `answer`, and `after`, the id to read on with.
`files` names the files that the agent made. `file` lists all files of the
conversation, and with the name or the id of one prints it, or writes it to
`--output-file`. Of two with the same name it takes the last one.
With `--wait` it comes back when the agent is done. After 100 seconds it comes back
too, with the status `working`, and `read` goes on from there. `--request 12` says
which request in HTTP it is about, `--new` starts a new conversation, and
`--session-id` asks the agent of another session.

You see the message in the panel, after the glyph of Claude, Codex, OMP or OpenCode
or the name of another agent. ↑ does not bring it back.

What the agent may do does not change, and a card waits for you: `send` and `read`
say so with `waits_for_person`, and no command answers it. While one waits, the
other agent cannot send a message. `--new` does not work while the agent works.
`stop` does, and also stops what you asked for.

The answer goes to the other agent, and so to the company behind its model. The
agent in the panel cannot use these commands.

## What leaves your computer

What the agent reads goes to the company behind its model, under your account
there. Sniper hides the values of cookies, `Authorization` and API key headers, in
OAST callbacks and relayed TCP data too, also where a URL or a body has them, and numbers them. For a value of 16
characters or more the same number is the same value, so the agent can tell whether two requests had the same one.
A shorter one has another number at each place, beginning with 0, because a guess with the number of the real one would
tell it. A comparison of two responses leaves the short ones out. It also hides a value whose name says that
it signs in, such as `access_token`, `password`, `client_secret` or `api_key`, in a
URL, JSON, XML, a form or a header of its own name, and an AWS secret key beside its id.
In a list such as `tokens` and in a script, as in `setItem("access_token", "…")`, it
hides what looks random, as words and names stand there too.
The name stays, and so do labels and places to fill in, such as `{{token}}`.
A sign-in you saved in Sniper the agent can put on a request by its name, for the
hosts it was saved for. It cannot save, update, rename or remove one. A request of
the agent that has a saved value anywhere in it, in its address, a header or its body,
is refused for any other host, unless a client of the session sends the value there
too. In the browser that holds for the addresses it opens and for what it types. The
value is found percent-encoded as well, as a sequence and the Fuzzer write it in a URL
or a form. One shorter than 16 characters is looked for under its own name only, and
one that the agent typed only once the request goes out: a refusal before that would tell
it that its guess is right. By its number, a short one goes back only to the host it was
read at. One that is written another way is not found: in Base64, cut in two, compressed or in
UTF-16. What you send yourself is not checked.

What a sequence or a scanner rule of its own takes out of a header is not shown to
it either, because a part of a cookie does not look like one.

Nor can it guess a hidden value letter by letter: a search of HTTP, WebSocket
connections or relayed data, a place it names for the Fuzzer and the text an attack
stops at are looked for in what it is shown. A sequence it runs takes a hidden value
whole or not at all. A pattern it puts in a sequence step or in a scanner, intercept or
Replace rule still meets the traffic as it is, so what comes of it tells
whether the pattern was there. A Replace rule can also break up a hidden value,
and Sniper does not hide what is left of it. So a rule that replaces anything always
shows its card, and in Never ask it is refused.

**The rest of a URL, a body or a page in the browser is sent as it is**, personal
data included. So is a token under a name that does not tell, when no header in the
session has carried it, when it is shorter than 16 characters, or when it is written
another way there, such as in Base64. Percent-encoded, as Sniper writes it in a URL or
a form, it is hidden and has a number of its own. Outside a URL or a form, a password
that is one capitalized word, several words, or not in Latin letters reads as a label
and is sent too.

Binary data is shown as hex with its text beside it, 256 bytes at a time, and where
something in it is hidden, as text or by its size alone. Nothing in such data may
name a password, as in a protobuf message. One that Sniper cannot tell is sent.

In a text file you send, the same values are hidden as in the traffic, and those of
headers wherever they stand in a line: in a log, a HAR file, source code that sets one,
or a `curl` command, with what its `-b` and `-u` have. A `cookies.txt` and a list of
cookies that a browser exported name no header, so **the cookies in them are sent** as
they are, unless the session has carried them. What the agent does not read of the file
stays on your computer.

**Nothing in an image is hidden**: not in one you send, and not in a response that
is one, which the agent sees when it reads that request.

Sniper keeps the conversation and the one before it in the session's folder,
beside the traffic, with their images and files, and deletes them with the session.
It writes them every ten seconds while the agent works, so if Sniper is killed the
conversation is there up to then, and says that Sniper ended.
What the agent may do is not kept: after a restart it asks before sending. OMP and OpenCode also save each conversation, so Sniper has
OpenCode delete it and removes OMP's file when the program ends. If Sniper is
killed, OpenCode's copy stays in its list of sessions. OMP puts a copy of each
image in `~/.omp/agent/blobs`, where it stays until you run `omp gc --blobs --apply`.

The provider's rules apply too: a model can refuse security work. If your OpenAI
account has Daybreak and it is on in Codex, the models that it covers show it
beside their name, and Sniper asks for it when you use one. Claude Code does not
tell Sniper whether your account is in the Cyber Verification Program.

<!-- {% endraw %} -->
