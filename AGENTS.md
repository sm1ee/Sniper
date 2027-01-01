# Working on Sniper

Notes for anyone — human or coding agent — making changes to this repository.

This file covers what you need to make a change *safely*. It deliberately does
not repeat [README.md](README.md) (what Sniper is, how to install it, the CLI
surface) or [docs/architecture.md](docs/architecture.md) (why it is built this
way). Read those for context; read this before you edit.

## 1. Orientation

Sniper is an intercepting proxy for web security testing: a Rust backend with an
embedded web UI. Three binaries come out of one crate.

| Binary | What it is |
| --- | --- |
| `sniper-desktop` | The shipped app. A native window (wry/WebKit) that hosts the UI and runs the proxy in-process. |
| `sniper` | The same server without a window. Useful for testing and for driving Sniper from elsewhere. |
| `sniper-cli` | A JSON-first CLI that talks to a running instance over its local HTTP API. |

The frontend in `web/` is plain HTML/CSS/JS with **no build step**. It is
compiled into the binary with `rust-embed` (`src/api.rs`), which has one
consequence worth internalising: **editing a `.js` or `.html` file does nothing
until you rebuild.**

## 2. Build, run, test

```bash
cargo run --bin sniper-desktop    # desktop app
cargo run --bin sniper            # headless server
cargo test --release --lib        # unit tests, ~20s
cargo test --release              # everything, including tests/
cargo fmt                         # required before committing
```

Three things that will cost you time if you learn them the hard way:

- **One runtime per data dir.** Sniper locks its data directory. Starting a
  second instance against the default `~/.sniper` fails — and worse, starting
  *one* instance against it attaches to whatever real session the developer has
  open. Never run a scratch build without setting `SNIPER_DATA_DIR`. Even
  `sniper --help` boots far enough to take the lock.
- **Universal builds need the rustup toolchain.** If Homebrew's Rust comes first
  on `PATH` the `x86_64-apple-darwin` standard library is missing and the build
  dies with `can't find crate for core`. Prefix release builds with
  `PATH="$HOME/.cargo/bin:$PATH"`.
- **Run the suite with `--release`.** `cargo test` works, but the release
  profile is what the packaging path builds, and the full suite finishes in
  about 20 seconds there — quick enough to run on every change.

## 3. Runtime testing

Unit tests do not exercise the proxy. Anything that touches capture, intercept,
replay, scope or persistence should be verified against a running instance
before you call it done. Run it isolated — never against `~/.sniper`:

```bash
SNIPER_DATA_DIR=/tmp/sniper-test \
SNIPER_UI_ADDR=127.0.0.1:18899 \
SNIPER_PROXY_ADDR=127.0.0.1:18890 \
  ./target/release/sniper &
```

Then drive it over the local API and send traffic through the proxy:

```bash
curl -s -X POST http://127.0.0.1:18899/api/runtime \
  -H 'content-type: application/json' \
  -d '{"intercept_enabled":true,"intercept_scope_only":false}'

curl -s -x http://127.0.0.1:18890 http://127.0.0.1:18891/some/path   # your own upstream
curl -s http://127.0.0.1:18899/api/intercepts
curl -s http://127.0.0.1:18899/api/transactions
```

Stand up a throwaway upstream (a few lines of Python is fine) rather than
pointing tests at a real host. Poll the queues instead of sleeping a fixed
interval — intercepts appear asynchronously.

## 4. Where things live

`docs/architecture.md` lists the modules. This is the reverse index: what to open for a
given change, including the parts that are easy to miss.

| Change | Files |
| --- | --- |
| Proxy path, MITM, replay | `src/proxy.rs` |
| A request that goes out byte for byte: from Replay, the Fuzzer, Sequence, and an edit in Intercept | `src/as_written.rs`, `AsWrittenConn` in `vendor/reqwest/src/as_written.rs`, `edit_as_written` in `src/proxy.rs`, and `check_read_one_way` there: what the agent, or a session that blocks outside Scope, may not hide in one from a proxy that reads it. A header without a space after its colon is one that no `HeaderRecord` can say: whoever has the text (the pages of Replay, the Fuzzer and Intercept, and `sniper-cli`) gives the places of those beside the request, as `unspaced`, and a Sequence step has its text. `places_in` in `src/model.rs` finds them again after a change of the headers |
| A `Host` that is not the server's | It is what is sent, never where a request goes. `src/match_replace.rs`, `keep_held_destination` in `src/api.rs` (Intercept, whoever edits), and in `src/proxy.rs` `forward_route` (the relay), `build_replay_outbound_uri_authority` and `address_under_host_name` (Replay, the Fuzzer and the rest, and the one case where TLS asks for the name in `Host`). `ClientBuilder::connects_to` in `vendor/reqwest` lets `:authority` be another name than the connection's. `tests/host_as_written.rs` has each way of changing it over each protocol |
| HTTP API and the UI server | `src/api.rs` (largest module, ~17k lines) |
| Session lifecycle and on-disk format | `src/session.rs`, `src/state.rs` |
| A proxy port for one session | `src/session_ports.rs` (numbers, the registry, `OwnListeners`), `open_session_port` and `close_session_port` in `src/state.rs`, `serve_session_port` and `end_session_port_work` in `src/proxy.rs`, the `proxy-port` routes in `src/api.rs`, `session port` in `src/bin/sniper-cli.rs` |
| Who made a session, and its group | `SessionMetadata` and `update_metadata` in `src/session.rs` (both are the registry's own, like the name: a save of the session must not put back its copy), `named_actor` and the `group` route in `src/api.rs`, the header in `api_client_builder` (`src/bin/sniper-cli.rs`), `sessionMakerMark`, `sessionSidebarLayout` and the drag handlers on the list (`web/app.js`), the dragged order in `src/ui_settings.rs`, `[data-actor]` in `web/styles.css` (one glyph for a Replay tab and for a session), `session group` in `src/bin/sniper-cli.rs` |
| The session list's own choices: pins, sort, what a row shows, kept groups, where Default is, folded sections, width | `sessionSidebarLayout`, `sessionFolderOrder`, `sessionSortOrder`, `sessionRowDetail`, `showSessionViewMenu` and `bindSessionSidebarResizer` (`web/app.js`); `session_pinned`, `session_sort`, `session_row_details`, `session_group_order`, `session_default_after`, `session_sections_collapsed` and `session_sidebar_width` in `src/ui_settings.rs`. They are the UI's alone: the registry and the CLI know none of them. A group no session is in exists only in `session_group_order`, and "Default" is the list's name for the sessions in no group, not a group |
| Sign-ins with a name | `src/sign_ins.rs` (what signs a request in, `put`, `carried`, `looks_signed_out`, and the store: a value goes only to a place it was saved for; `newest` is what a send asks, and it takes a newer value by itself only where a token names the same account; `SignIns::whose` is the one rule for whose a request is, and `carried`, `had`, `owner` and `was` say what counts for who asks: `whose_a_request_is_whoever_asks` in `sign_ins_tests.rs` is the table of what each answers, so add a row before you change it. `goes_on_as` is as whom a check sends one again: with the newest token of the account that its own names, only where `only_reads` in `src/access/plan.rs` says that it changes nothing, an answer in History gave that token to a client (`Taken`), and nothing else in the request says whose it is. `renew` replaces what signs in and no plain word, such as a role or `acting_user`, and where the old token stays in the address or the body `is_renewed_in_part` keeps the request as it was. Check token never asks it. `retested_as` is the same for a Retest, and only where the token was the newest one when the request went out and has ended since, and the control was let in with the same one: that an old one still works can be what was found. The result then says "with a newer token". Where a check ends signed out, `newer_one` names the row that Update would take, as nothing takes it by itself), its routes in `src/sign_ins/routes.rs`, `web/sign-ins.js` with `bindSignIns` and, for a WebSocket tab, `showWsConnectMenu` in `web/app.js`, `SignInCommand` and `SignInArgs` in `src/bin/sniper-cli.rs`, `SignInFrom` in `src/bin/sniper-cli/mcp.rs`. The agent sees names: `values_in` hides the values of every session from it, and `check` refuses them to another host wherever they stand in a request: at each send (`check_agent_target` in `src/proxy.rs`) and before a tab is left in Replay (`/api/agent/open`). An answer that costs the agent no send must not depend on whether a short value it typed is a saved one, or it can try them all: `short_in` of `check` |
| Check access: who else gets an endpoint's data | `src/access/plan.rs` (which requests go out and why the rest does not: `LeftOut`, whose words `web/access.js` repeats), `src/access/verdict.rs` (`judge`, the only verdict; in doubt it is `Unclear`), `src/access.rs` (the run, what a session keeps, the routes), `src/access/cache.rs` (the column Cache: the forms, which hosts show a cache, and the request that shows no cache was needed; never without a random name in the address, or others get the copy), `SentFrom::Access` in `src/proxy.rs`, `web/access.js` with `accessHost` in `web/app.js`, `AccessCommand` in `src/bin/sniper-cli.rs`, `access` in `src/agent/acts.rs` (one card for a check). Its rows carry `ACCESS_NOTE`, so their paths are no sign of the site (`is_a_guess`) |
| Check change: whether a write as another account, or as another site, took effect | `src/access/change.rs` (`looks` picks the GETs and the queries of GraphQL, `judge` says what came of it and leaves out what changes by itself, `CheckChange::go` is the only place that sends the write: it goes out once, whatever comes of it), `src/access/change/also.rs` (Also send, for mass assignment: `pairs` finds the objects that the write and the look both have, `goes_to` says into which of them a field goes, `Names` how a form writes a list, or that nobody can tell, and `judge` says that a field was set only where `sets` finds the very value in place of another one, and at the place of the thing itself (`own_places`), and "Unchanged" only where `hides` finds nothing that keeps the look from showing the write; its table test has a page for each way to be wrong), `src/access/change/forged.rs` (As another site, for CSRF: `type_of` and `forge` make what a page of another site can have a browser send, over `sent_from` and `cookies` in `src/access/other_site.rs`, the query and the body go as they are, since a delete without the thing it names can be one of all, and nothing goes out where a header stays behind that keeps the server from doing more. It gives no verdict and writes no finding, as each rule that did was wrong for some app: `told` has what the write was answered, whether nothing changed, and by `needs` what such a page has to know, and the person or the agent judges. `hide_rest` leaves of a change only what was sent and what can be no secret), `src/access/change/without.rs` (Leave out: `parts` names each thing that a write can go without, and the person picks one, never a check; the rest of the write stays byte for byte, and `stood_by_name` in `src/access/change.rs` keeps "Unchanged" from a write whose values an earlier one has set), `web/check-change.js` with `checkReplayTabChange` in `web/app.js`, `access change` in `src/bin/sniper-cli.rs`, `change` in `src/agent/acts.rs` (one card, asked in every mode but Never ask) |
| Try ways around: whether a 401 or 403 is only that of a proxy in front | `src/access/around.rs` (`WAYS` is the table of the ways, `says` and `beside` tell what a way came to: a 200 counts only where a path that does not exist gets something else in the same way, and `Run::go` sends, never more than `Plan::sends`), `Sender` and `wait_for` in `src/access.rs`, which it shares with Check change, `web/around.js` with `openContextMenu` in `web/app.js`, `access around` in `src/bin/sniper-cli.rs`, `around` in `src/agent/acts.rs` (one card, asked in every mode but Never ask) |
| Try as another site: whether a page of another site can read an answer, or open a WebSocket, with the person's cookies | `src/access/other_site.rs` (`origins` is the table of what goes out as `Origin`, `sent_from` makes the request that a browser would send, without what the app adds, `cookies` reads in HTTP whether a browser sends the cookie from there, `Script` is what any page can run, and `Run::look` says what came of it: `Run::send` is the only place that sends, never more than `Plan::sends`), over `to_send_again` in `src/access/inputs.rs` and `wait_for` in `src/access.rs`. `send_handshake` in `src/proxy.rs` sends that of a WebSocket for it and for Retest, with the guards of Replay, and no frame, and `listen` there hears what the server says by itself for a second: many look at the cookie and the origin only behind the 101. The row has all of these messages (`NEXT_MESSAGE`); `judged` reads the first as an answer, and a later one can only make it unclear. In doubt it writes nothing: `other_site_tests.rs` has a page for each way to be wrong, so add one before you change a rule. A POST, PUT, PATCH or DELETE is `src/access/other_site/writes.rs`: `lacks` reads the answer to OPTIONS as a browser does, and the write goes out once at most, whatever comes of it, so its finding has no `check` that a Retest could send; all headers of the app go along, since a write without what names the thing can reach all, only the cookies that a browser holds back stay here, and `Plan::goes` says so before; it is never sent signed out, so `signed_out` looks for such a row in HTTP, and without one nothing is found; `needs` of `src/access/change/forged.rs` says what such a page has to know, and `writes_tests.rs` has its servers. `is_its_own`, which `Retested::leave_out` asks, keeps the passive scan from listing each origin that it sent. `web/other-site.js` over the dialog of `web/around.js`, with `openContextMenu` and `showFindingDetail` in `web/app.js`, `access other-site` in `src/bin/sniper-cli.rs`, `other_site` in `src/agent/acts.rs` (one card, asked in every mode but Never ask) |
| Check token: whether a server takes a JWT that nobody signed | `src/access/token.rs` (`Way` is what is done to a token, and never makes it that of somebody else or of nobody, as an app that reads no signature can make or change an account by it, `ways` which go out, `keys` finds the public key in HTTP, `Beside` is what else may sign in or renew a token, by `may_renew`, which goes by the length of a value and never by its words, `Run::make_small` leaves it out while each good token is there, and ends the check where the answer needs it: it never goes out beside a forged token, nor a part of it by itself, `Run::look` tells which token the answer needs, and ends the check before one goes out without another that `can_renew` it, `untried` names each JWT that got no forged one, `given` compares an answer with the person's own by whole values, and never by a word, `without_sent` and `without_left_out` take what was sent out of what is compared, `found` is the only place that says "Accepted": `Run::send` is the only one that sends, never more than `Plan::sends`), over what `src/access/other_site.rs` has for both. In doubt it says unclear: `token_tests.rs` has a server for each way to be wrong, so add one before you change a rule. `signed_id` of `FindingCheck` in `src/recheck.rs` is the signed request that tells a repair from a token that ended. `elsewhere` names the first folders of the host where HTTP has a token of the same account and nothing was checked, and sends nothing. No text has the value of a token, and `is_its_own`, which `Retested::leave_out` asks, keeps the passive scan from listing those that were made here. `has_jwt` in the rows of HTTP is for the menu; `saved.v1.http.list` leaves it out. `web/check-token.js` over the dialog of `web/around.js`, with `openContextMenu` and `showReplaySendMenu` in `web/app.js`, `access token` in `src/bin/sniper-cli.rs`, `check_token` in `src/agent/acts.rs` (one card, asked in every mode but Never ask) |
| How far a check is, and its Stop | `Going` and `follow` in `src/access.rs`: a window gives its run an id at random (`x-sniper-run`), which is of that run alone, asks by it, and stops the run by a POST. The check then answers at its next request with what it found, and in doubt a value is unclear. `src/not_called/scripts.rs` and a run of a Sequence (`Caller` in `src/sequence.rs`, `runCurrentSequence` in `web/app.js`) have their Stop from there too. So has Send at once (`send` in `src/at_once.rs`), which does not wait for the answers that are still out. `ask` in `web/at-once.js` is the line in the windows. A new check of this kind goes through `wait_for`, which does all of it. What its window leads to goes through `openRow` and `openFinding` of `replayDialogHost` (`web/app.js`), which keep the result behind **Back to …** (`leaveCheck`) |
| Check inputs: which value of a request makes the server stumble | `src/access/inputs.rs` (`inputs` picks the values and leaves out what signs in: a password by `is_a_password`, a code for one time, a PIN or a key by `is_a_code_or_key`, and in a request that signs in all but `names_the_user`. `src/access/inputs/accounts.rs` has what a server counts the wrong ones of, wherever it stands in a request (`held`), for Guess parameters too. Nothing goes out with another one than the captured one: a server can count it, and a code that looks wrong can be somebody else's. `warns` is what the person says yes to (`can_lock`), and `came_again` ends the check at the first request as it is that gets another answer than the captured one. A name that nobody knows needs no list, since `is_one_more` lets two changed requests go out in a row and then the right one. `accounts_tests.rs` has a server that locks for each place and each refusal, so add one before you change a rule. `Run::check` is what goes out for one, `is_like` compares two answers without what was sent, and `Run::send` stops at `Plan::sends`; `Asker::watch` tells a server that blocks or signs out the check, and what came since is unclear, and `is_limited` a limit that blocks now and then from a filter), over `Sender` and `wait_for` in `src/access.rs`. In doubt it writes nothing: `nothing_is_written_in_doubt` in `inputs_tests.rs` has a page for each way to be wrong, so add one before you change a rule. Whether the server calls an address that a value names is `src/access/inputs/addresses.rs`, over `own_payload` and `poll_session` in `src/oast.rs`: only a callback counts and no answer does, and a control where no app reads one tells a filter that calls whatever it sees. It can take its time, so what was called goes out in three rounds, each with a control of its own. What can be compared of a page that changes by itself is `src/access/inputs/moves.rs`: too little of it, and the value is unclear; `moves_tests.rs` runs each such page over 40 chances. An operator of a document database is `src/access/inputs/operators.rs`, which goes out only in a sign-in with a password: an app can drop a filter that is no text, and three lists of words that read or change were each found to let a request through that then changed every row. Do not write a fourth. The values of XML are read by `src/access/inputs/xml.rs`, which leaves out what it cannot write back byte for byte, and `src/access/inputs/entities.rs` puts a DOCTYPE in front of them (XXE): only the text of a file of the system or a callback is a finding, and an address in an entity that nothing uses is its control. A value of XML has each name that its element, its attributes, a `<key>` in front of it and the elements above give it (`Xml::others`), and the one that tells a secret counts; no name shows a `key`. Where nobody named the arguments (`arg0`), the name of the operation says what they are, or the person is told (`Plan::unnamed`), as of the variables beside the hash of a GraphQL query. What a value reaches beside that is `src/access/inputs/reaches.rs`: a file of the server (in a request that can write or delete the file that it names, only one that nothing can change), the place that a browser is sent to (`leads_to` reads the answer as a browser does), and a header of the answer. It is tried only in a value that `Input::reaches` picks, which costs the others nothing, and only its own proof is a finding. A finding has the rule `agent:inputs`, which outlives a rescan in older versions too. What the passive scan would say once more of its rows is left out by `is_proved_by_inputs` in `src/scanner.rs`, and of those of a Retest by `Retested` in `src/access/inputs.rs`, the one place that the live scan, a rescan and the load of a journal ask for all the checks, as is the redirect to an address at the OAST server where the check has proved another one: that finding is written before these addresses go out. What came once and not again is unclear, and is told with its row (`Judged::Once`). `web/inputs.js` with `openFinding` in `web/app.js`, `findings check-inputs` in `src/bin/sniper-cli.rs`, `check_inputs` in `src/agent/acts.rs` (one card, asked in every mode but Never ask; GET and HEAD alone) |
| Guess parameters: names that an endpoint takes and nothing shows | `src/access/params.rs` (`of_the_session` picks the names that the session has, `Plan::with` puts a made-up name on each side of the others, and `come_back` counts by these two which values the page shows anyway, `Run::fit` finds how many the server takes at a time, `Run::look` ends a group only when the names that are left do nothing together, `Run::confirm` is what makes a name count, `FLAGS` go out with 1 and true too, as `debug=1`, after made-up ones that are on do nothing, `Still` is what can be compared of a page that changes by itself, `Run::tells_apart` shows, before any guess goes out, whether the cache looks at the names of an address, for whoever asks as that request does: a cache can begin late, keep nothing of a session, or be one of several, so no HIT proves nothing. `Run::ask_the_cache` asks whether a cache gives the value of a header to others, only as somebody for whom that was shown, and `ask` ends the run at any guess that a cache answers), `src/access/params/lists.rs` (a value of the query that is a list, as `expand=tags,uploader`: `lists` tells one by a field of the answer in it and tries the others, each time with a random name beside it, or a cache keeps the account's answer where anybody can ask for it, so that it comes after `fit`, `Known` is what the answers have without one, `news_of` takes of what is new only the fields below the field of that name, or in a list with the things whose IDs the rows have there, since all else can say what was asked for, and `has_the_rows` keeps a filter or an order out), `src/access/params.txt` (the list, the likeliest first; its test says what never goes in: a header that ends, moves or signs in a request, and a name that does something in an old app, by `ACTS`), over `Asker` in `src/access/inputs.rs`, which it shares with Check inputs. A value is `7-` and a random name, so that a row is known for a guess (`has_random_name`), and `is_made_up` tells Check inputs, which can go on with such a row, the names that are there for comparison alone, and `PARAMS_NOTE` keeps the names out of what the site is known to have. In doubt it writes nothing: `params_models.rs` has some 60 pages, and 30 with a list, with what must come out of twenty runs over each, so add one there before you change a rule. `NAMES` in `web/inputs.js`, `findings guess-parameters` in `src/bin/sniper-cli.rs`, `guess_parameters` in `src/agent/acts.rs` (one card, asked in every mode but Never ask) |
| Replay's tab strip: its rows, groups, and who opened or changed a tab | `ReplayTabState`, `replay_row` and `mark_cli_replay_tabs` in `src/workspace.rs`; `--group` and `--label` in `src/bin/sniper-cli.rs`; `replayTabRow`, `gatherReplayTabGroups`, `shownReplayTabs`, `renderReplayTabs` and the drag code around `commitReplayTabDrag` (`web/app.js`). A group is the tabs that carry its name, so it has no record of its own; which ones are folded is `folded_groups`. A `group` left out of a CLI save is an older CLI's, and the server keeps the one it has |
| The agent beside a session | `src/agent.rs` (conversations, what may be sent, cards, grants), `src/agent/run.rs` (finding and running Claude Code, Codex, OMP and OpenCode, their model lists with the efforts and whether a model has Fast; a program is a `Dialect`, and one that speaks the Agent Client Protocol is `Acp`; what a program writes of a conversation goes in `forget` or in the run's own folder), `src/agent/hidden.rs` (finding sign-in values in a text; whatever the agent searches is searched without them, by `Unseen`, or it guesses one letter by letter), `src/agent/pictures.rs` (the images of a message: what is taken, how large, and where they are kept; `picture_response` in `src/api.rs` serves them and those of History), `src/agent/files.rs` (the files that the agent makes and those that the person sends: their names, sizes and number; the message to a program names one, and `file_read` in `src/bin/sniper-cli/mcp.rs` gives its text without what signs in, by `in_headers` in `src/agent/hidden.rs` too; `readFile` in `web/agent.js` tells a text from an image, `fileParts` and `view` there show one, `showFile` in `web/app.js` is its window, and a page there is drawn as Render draws one), `src/agent/shown.rs` (whether a send is of the request that a card showed; it reads the text of a tab as `sniper-cli` does, and a test there holds the two together), `src/agent/progress.rs` and `src/bin/sniper-cli/agent.rs` (an agent outside Sniper that gives this one work with `sniper-cli agent`: how far a turn is, its answer and the files; `from` on a message is who sent it), `src/agent/acts.rs` (what a write of the agent does, in the words of its card; a route that is not there is refused), `src/bin/sniper-cli/mcp.rs` and `actions.rs` beside it (its tools; every text they give goes through `hide`, and `NOT_OFFERED` is what `action` leaves out), the `/api/agent` routes and the grant check in `src/api.rs`, `check_agent_target` in `src/proxy.rs` (keeps it from Sniper's own ports), `AgentSettingsSnapshot` in `src/ui_settings.rs`, `web/agent.js`, `web/agent-code.js` (the colours of code in an answer), and `bindAgentPanel` and `showChoiceMenu` in `web/app.js`. A limit belongs in the server: the agent's own permission settings differ from program to program. `tests/agents/` holds a stand-in for each program |
| The agent in a browser | `src/browser/drive.rs` (the steps, the page that was read last, which browser, whether the person has it), `src/browser/drive/cdp.rs` (Chrome, Edge, Brave and Chromium), `tree.rs` beside it (their page as text), `ego.rs` and `ego.js` (ego lite, by the API of its own guide), `in_the_browser` in `src/agent/acts.rs` (the card, and the origins the round may act on), `/api/browser/page` in `src/api.rs`, `browser_read` and `browser_do` in `src/bin/sniper-cli/mcp.rs`. Nothing the agent wrote is part of a script: it is data beside a fixed one. In Chrome that one runs in a world of its own; in ego lite it runs among the page's scripts, which see what it is given and can change what it finds. A step that can make a page send belongs in `Step::acts`, or it runs without a card. `tests/agents/devtools.rs` and `tests/agents/ego-browser` stand in for the browsers |
| Requests that arrive at the same moment | `src/at_once.rs` (`Holding` keeps the end of each request back, `send` knows when they go, and the route), `HeldConn` in `vendor/reqwest/src/held.rs`, which it is under, `send_replay_at_once` and `SentFrom::AtOnce` in `src/proxy.rs`: each request goes through all of Replay's checks, and must keep doing so. `web/at-once.js` with `sendReplayTabsAtOnce` in `web/app.js`, `replay at-once` in `src/bin/sniper-cli.rs`, `at_once` in `src/agent/acts.rs` (one card for them all, which asks each time). `tests/at_once.rs` has the measurement of how far apart the ends arrive. What a GET shows before and after them is `src/access/change/at_once.rs`, with the looks and `seen` of `src/access/change.rs`: it says what changed, also of a number that changes by itself (`Moved`), and gives no verdict, as how often is right is the person's to know. It has a route of its own, so that an older version refuses a `--dry-run` with a look and does not send |
| Transaction storage, filtering, sorting | `src/store.rs` |
| The row of an answer that is still open (SSE) | `show_so_far` in `src/proxy.rs` and `src/store.rs`: who opens the row gets what has come so far, out of the memory of the task that reads the answer. The row itself, the journal and the scan wait for its end. `followOpenAnswer` in `web/app.js` reads the row on screen again. `MessageRecord::from_answer` in `src/model.rs` opens a compressed answer as far as it goes and says what is wrong with it; a request stays as it came, since Replay sends it. `keep_how_it_began` in `src/proxy.rs` has the first bytes as they came, for the note of a 1xx and for an answer whose Transfer-Encoding is refused |
| Opening a pre-wired browser | `src/browser.rs` (launch, SPKI trust, profile, which browser `auto` picks), `launch_browser` and `set_browser_preference` in `src/api.rs`, the saved default in `src/ui_settings.rs`, `capture browser` in `src/bin/sniper-cli.rs`, the launcher in `web/` (one component mounted by `[data-browser-launcher]`). A browser for a session with its own port: `browser_launch_target` in `src/api.rs`, `LaunchContext::for_session`, and the profiles in `browser-profiles/session-<id>/`, which `recover_driver_ports` and `sweep_session_profiles` read. The cookies a browser starts with when sign-ins are shared: `signed_in_profiles` and `share_sign_ins` (`src/browser.rs`), switched by `share_sign_ins` in `src/ui_settings.rs` |
| What a browser sends by itself | `build_args` in `src/browser.rs` starts it without most of that; `is_a_browser_request` in `src/model.rs` tells the rest by three headers, **the only test for it** and no list of hosts. Whatever leaves such a row out asks `is_the_browsers_own` (`src/scope.rs`), which keeps one to a host that the Scope names: a target must not go unseen. `hide_browser_requests` hides them in HTTP (a default there, a flag in the CLI); the Map, Scope and Findings never have them. What the checks, the Fuzzer and Active Scan sent is `is_a_guess` there, and `hide_sent_by_checks` leaves it out of HTTP, off by default. `saved.v1.http.list` leaves `browser_request` and `sent_by_check` out, since its schema is closed. Sniper's own page, `http://sniper/`, is in HTTP and nowhere else: `is_the_page_of_sniper` in `src/model.rs` tells it, and an imported row of a host with that name is of the target |
| Checking a finding again | `src/recheck.rs` (what shows a bug, the condition that is held to both captured responses, the plan, the sends and the verdict; it reads a response without what is hidden from the agent, which wrote the condition; where Check inputs found that a value leads to another site, `leads_to` counts in place of the condition: the host that a browser is sent to, by `site_led_to` in `src/access/inputs/reaches.rs`), `renew` in `src/sign_ins.rs`, `check` of `ScannerFinding` with `set_checked` and `needed_requests` in `src/scanner.rs` (the second keeps the rows from `src/history_retention.rs`), `add_finding` in `src/api.rs`, `recheck` in `src/agent/acts.rs` (its card), `finding_add` in `src/bin/sniper-cli/mcp.rs`, `findings retest` in `src/bin/sniper-cli.rs`, and `showFindingCheck` and `retestFinding` in `web/app.js`. A finding that needs the requests before it has `steps` in place of `check` (`src/recheck/steps.rs`), since an older version would send its last request alone and call it gone: `FindingSteps::of` takes them from the newest run of a Sequence that has the row behind the first step, `Steps::of` refuses before anything goes out, and `check` there runs the Sequence once by `run_sequence`, which is the only way that steps are sent. It has no control, so it never says gone. `STEPS_HEADER` in `src/recheck.rs` names the steps that a refusal lists, and the yes of the window holds for these alone. `addFindingTo` in `web/app.js` asks `/api/findings/steps` what a row would have, and `tests/finding_steps.rs` has the servers. The words of a result are made in `outcome` alone, also for a finding that Check inputs comes upon again (`Checked::found_again`). An answer without the bug is no repair by itself: `says_nothing`, and the control beside its captured status, tell it from a server that fails, and `shows_a_cache` and `out_of_a_cache` from a copy that a cache gave or can have given without a word: then or now, that says nothing of the app. Nor does a status alone show the bug in an answer that is another one (`is_by_chance`) |
| A finding as a report | `src/report.rs` makes the text for the UI, the CLI and the agent; what is hidden in it is what is hidden from the agent (`unseen_in`) and what `secrets_to_hide` in `src/access/inputs/accounts.rs` finds in its addresses, as it goes to other people. `Sought` in `accounts.rs` looks for a value in each way that JSON, an address and HTML write it, so nothing here looks for one as it is. Nobody finds each secret in a file, so where a rule found a file, a secret, code or an error in the answer (`is_of_all_of_an_answer` in `src/scanner.rs`, which goes by the titles), no report has anything of its body, whoever wrote the finding, nor has one that `can_have_passwords` names, such as a comment. It names a line there only where the rule gave one itself (`scan_for_report`): `infer_finding_location` takes the first with that name, which can be another one. The agent reads the evidence, and of code and logs only `kind_of_text`. For another rule a report shows two lines on either side, and for the agent, a person or a check 30 lines, without what `named` in `src/scanner/credentials.rs` finds under the name of a secret. The steps before a finding are each made by the `request_of` that makes its own request, and what is hidden in one step, or in the answer to it, is hidden by its value in all of them: a step before is often a sign-in, and the next one sends its token where no name tells what it is. `column_of_finding` in `src/scanner.rs`, `copyFindingsReport` in `web/app.js`, `findings report` in `src/bin/sniper-cli.rs` |
| What a person or an agent changed in a finding | `edit` of `ScannerFinding` with `edit_with`, `read` and `set_edit` in `src/scanner.rs`: it lies over the finding, whose own `title`, `severity` and `detail` stay, as the keys of `seen` and what a report leaves out go by them. **Whatever shows a finding asks `title_now`, `severity_now` and `detail_now`.** The words of a rule stay, with a note beside them; one that was added (`is_added`) gets others. `edit_for` says what of an edit holds for the same finding found anew: no severity that was set in view of another one, and nothing over what somebody has just written. `edit_finding` in `src/api.rs`, the card in `src/agent/acts.rs`, `editFinding`, `saveFindingEdit` and `findingNote` in `web/app.js`, `FindingEditArgs` in `src/bin/sniper-cli.rs` |
| Hiding a finding, and one the person adds | `hidden` of `ScannerFinding` with `set_hidden` and `list_hidden` in `src/scanner.rs`: it stays in the store, so that the key of `seen` keeps the same one away, and `replace_listed` and `rescan_findings` keep it hidden. Whatever counts or marks findings leaves it out. `hide_findings` and `add_finding` in `src/api.rs` (`agent:you` is the person, and an agent that drives `sniper-cli` has its name there, by `named_actor`: older versions keep an `agent:` rule over a rescan), the card in `src/agent/acts.rs`, `hideFindings`, `showHiddenFindings` and `askForFinding` in `web/app.js`, `FindingAddArgs` in `src/bin/sniper-cli.rs` |
| A passive rule | `scan_transaction` in `src/scanner.rs` (the rules, and `BUILTIN_RULES` that turns them off), `src/scanner/failures.rs` (what a server shows when it fails: a row of `PRINTS` for each language), `debug_pages.rs` beside it (a row of `PAGES` for each page that a framework shows to its developers), `quoted.rs` (`Answer`: **the only test** for a text that quotes an error or source code; ask it in each rule for these), `leaks.rs` (secrets and personal data that no single pattern tells; a key with a form of its own is a line in `PATTERNS`), `credentials.rs` (what stands under the name of a secret, and what a copied report hides), `served.rs` (files, storage, caches and hosts left behind; a file is a row of `FILES`), `source_code.rs` (source code, a row of `SOURCE_CODE` by its tag or of `BY_NAME` by its name, files of the system in `GIVEN`), `sent_host.rs` (a site that takes its name from the request), `opened_socket.rs` (a WebSocket that opened for a page of another site: it reads the row of the 101, which `forward_websocket_request` in `src/proxy.rs` hands to the scan by itself), `signed.rs` (links and upload policies that are signed, and one signature on links to two files), `script_flows.rs` (a value of the address that a script writes or runs), `sign_in_flow.rs` (OAuth). Each has a table test with what it must not find. What a rule needs in a body before it can find anything belongs in a list of `words.rs`: one pass looks for the words of all rules, and a rule that searches the whole body by itself costs each page once more. `finding_scope` says what one finding is, or each request adds one, and `is_one_cause_for_a_site` which are of a site and list its other hosts in `also_at`. A finding whose evidence has only the name of a password comes from `of_passwords`: one for all of them in the answer, with a digest over all, or a new one hides behind one that is listed. The digest is for the key alone, `scan_for_session` salts it, `ScannerStore::get` leaves it out, and `has_its_most` ends the list for an address with another password each time. A pattern behind a word that an answer needs first is `late`: all of them take 50 MB, and `tests/scanner_memory.rs` measures what a few answers build. A rescan looks at several rows at the same time (`RescanRules::look`): a rule that asks what came before belongs in `Rescan::add`, which gets the rows in their order |
| Input that comes back in a page unescaped | `src/scanner/returned_input.rs` (`place_at` tells where in the page a value stands, and its table test has a case for each place), `earlier_pages` in `src/store.rs` (what the page had anyway) |
| A rule that asks the rows before | `asks_history` and `find_in_history` in `src/scanner.rs`, for the live scan (`findings_in_history` in `src/proxy.rs`) and for `Rescan`, which gets the store by `with_history`; `earlier` in `src/store.rs` finds them without their bodies, and `whole` reads one. `src/scanner/unsigned.rs` is one: a JWT that nobody signed, and what came back for it. Only a refused row without any token shows that an answer needs one: the person's own `sub` stands in public answers too. In doubt it is no **High**. `code_sent` in `src/scanner/sign_in_flow.rs` is another: a code that came back where its sign-in asked for and that a browser takes on to another site |
| A sign-in link that reaches another site | `src/scanner/sent_links.rs` (which names sign in, who is the identity provider), `values` in `src/scanner/returned_input.rs` (what a request sends, by name), `Rescan` in `src/scanner.rs`, which gets the Scope by `with_scope`. The value stays out of the finding |
| The Service Map | `service_map_all_rows` in `src/store.rs` reads every row for the window, `service_map_snapshot_blocking_for_catalog` the newest ones for the CLI, and `MapBuilder` in `src/service_map.rs` puts either together. What it takes from a row is taken once (`src/service_map_parts.rs`): the row's `CachedSummary` has the numbers of it. So a new field of `ServiceMapRow` that the map shows needs its place in `RowParts` too, and whoever changes a row without a new summary sets its `map_numbers` back. `store_service_map_parts_tests.rs` compares both ways of reading after changes at random |
| Endpoints that the app names and nobody called | `src/not_called.rs` (which captured texts are read, whose page a script is of, what is kept of a text until it is another one (`TextsRead`), and in `not_called` and `reads_as_a_path` what is no endpoint: its table test has a case for each; a request with `{id}` still in its path calls nothing, by `has_unfilled_name` in `src/service_map.rs`), `extract_named` in `src/recon_sources.rs` (Recon must not get what this reads of a template: it would send a request to `/orders/{id}`) with `JsMethods` beside it, the method that a script writes next to a path, `not-called` in `src/api.rs`, `not_called_text` in `src/bin/sniper-cli/mcp.rs`, `loadNotCalled` in `web/service-map.js`, `openLikeRequestInReplay` in `web/app.js` |
| Scripts that the app names and did not load | `src/not_called/scripts.rs` (`named_in` reads the names as Vite, Next.js and webpack write them, with a real output of each in its table test, and guesses none; the run and its routes), `inline_scripts` in `src/recon_sources.rs` (the code in a page itself), `SentFrom::Script` in `src/proxy.rs`: each request goes through all of Replay's checks. Its rows carry `SCRIPT_NOTE`, which is no guess (`is_a_guess`), or what they name would not be read. The source maps go with them: `named_by` in `src/source_maps.rs` reads where a script says its map is, and `Missing::maps` picks the few that are tried beside a script without one, by what earlier rows of HTTP say of its folder. Their rows carry `SOURCE_MAP_NOTE`, which is a guess, and no reader of scripts takes one (`is_map_path`): it has all that its script has once more. `SentFrom::SourceMap` keeps one whole where another body is cut. `getScripts` and `askWhatIsLeft` in `web/service-map.js` (a run asks for the count alone: the whole list can take half a second for 60 MB of scripts), `scope service-map get-scripts` in `src/bin/sniper-cli.rs`, `get_scripts` in `src/agent/acts.rs` (one card for them all, which asks each time). `tests/get_scripts.rs` |
| What a GraphQL schema lists | `src/not_called/schema.rs` (`of` tells a schema, `listed` makes a text for each query and mutation: a mutation must do nothing when it is sent as it opens; its limits have a test), which `described_in` in `src/not_called.rs` and `read` in `src/import/definitions.rs` ask. `by_field` of `Named` and `fields` of `Operations` in `src/graphql.rs`: a field was called when a request asked for it, under whatever name, and a row of an older version without `fields` has its body read again. `asks_for_the_schema` tells which answers are read. `askForSchema` in `web/graphql-query.js` with `openContextMenu` in `web/app.js` |
| The names of GraphQL operations | `src/graphql.rs`: `of` (what is GraphQL and what it does; in doubt nothing, since Check access sends a query again; `Kind::Unknown` is a hash without its text, which goes out by GET alone), `in_script` and `not_called` (the ones that a captured script has the text of). `given` says what a query gives each variable to: `Given` in `src/access/inputs.rs` lets the checks go by that name too, and `variables` there hides the value by it, also in a text of JSON, in an address and in a form. `uses` beside it is what a request uses a variable for: what stands for a hidden value goes back (`put_back` in `src/bin/sniper-cli/mcp.rs`) only where that is the same, and in doubt nowhere. The query can be in the address and the variables in the body, so who shows a body by itself asks `named_beside` in `src/agent/hidden.rs`. The store calls `of_record` when a row is made or changed and keeps it as `graphql` of `TransactionRecord`, because bodies are on disk: a row of an older version has none. `operation` in the rows of HTTP, in `ServiceEndpoint`, in `Endpoint` of `src/access/plan.rs` and in `NotCalled` is its `title`. `saved.v1.http.list` leaves it out, as `browser_request`. `graphql_error` in `src/access/verdict.rs` tells a refusal that comes as 200 |
| The original source in a source map | `src/source_maps.rs`: `of` is **the only reader** of a map, also of one inside a script. It reads a map that is cut off up to where it ends, gives each file the name that the app knows, and says which are of a library. The finding (`source_map` in `src/scanner/served.rs`), `get_source_map` in `src/api.rs`, `source` of the agent's `request_read` in `src/bin/sniper-cli/mcp.rs` (all of it goes through `hide`, the names before they are searched) and `capture http get --sources` have it from there. `web/sources.js` has the list beside the response in HTTP and in Replay, with `historySources` and `replaySources` in `web/app.js`: the file stands in the pane's own editor, so search and copy need nothing more. It draws the rows in view alone, as a map can have 5,000 files. `fileLanguage` in `web/agent-code.js` has the colours |
| The values in the Inspector, and what one says that is Base64 | `renderInspectorValues` and `readableBase64` in `web/app.js`: in doubt it says nothing. `tests/inspector-values.test.cjs` has the words and the random tokens that it must leave alone, so add a case before you change the rule |
| What differs between two responses | `compare` in `src/response_changes.rs` — **the only comparison** that goes by field and by word; what is noise is its last part. `capture http compare` in `src/bin/sniper-cli.rs`; `compared_to` of the agent's `request_read` in `src/bin/sniper-cli/compared.rs`, which compares what `hide` left; Replay's Changes button in `web/replay-changes.js`, with `replayChangesHost` in `web/app.js` and `/api/replay/compare` |
| JWTs signed with a secret anybody knows | `src/scanner/jwt_secrets.rs` (how it is tried and what is remembered), `src/scanner/jwt_secrets.txt` (the list: published examples, defaults and plain words, never a key found in use), `known_jwt_secret_findings` in `src/proxy.rs`, `Rescan` in `src/scanner.rs`. `Sign` in Tools is `customjwt.sign` (`web/decoder/lib/custom-jwt.js`) |
| Scope matching | `src/scope.rs` — **the only matcher**; do not add a second one |
| Keeping requests outside Scope from leaving | `check_destination` in `src/upstream_proxy.rs` decides; `block_out_of_scope` in `src/runtime.rs`; `refuse_outside_scope` and `log_blocked_tunnel` in `src/proxy.rs` show it; the switch is `renderTargetScopeBlock` in `web/app.js`, `scope set-scope --block-out-of-scope` in `src/bin/sniper-cli.rs`; `tests/scope_block.rs` |
| Connect elsewhere: a host that is reached at another server | `ConnectElsewhere`, `elsewhere` and `apply` in `src/upstream_proxy.rs` decide, one step and never a second entry; `ClientBuilder::dials` in `vendor/reqwest` leads the connection and leaves the name in TLS; `connect_elsewhere` in `src/runtime.rs`. The row keeps the host, and `led_note` and `led_tunnel_note` in `src/proxy.rs` say where it went. The guards for Sniper's own ports look at both servers, Scope at the host alone. `renderConnectElsewhere` in `web/app.js`, `capture connect-elsewhere` in `src/bin/sniper-cli.rs`, `elsewhere_lines` in `src/agent/acts.rs`, the table test in `tests/host_as_written.rs` |
| Bringing in a file | `src/import.rs` (what a file is, and the route), `src/import/har.rs`, `src/import/burp.rs` (which reads the XML that Burp writes and steps over a DTD), `src/import/postman.rs`, `src/import/definitions.rs` (which files are API definitions, and those that a session has). Rows go in by `store_record_and_scan_unconditionally` (`src/proxy.rs`) and by nothing that looks at new hosts: that would send. `importFile` in `web/app.js`, `capture http import` in `src/bin/sniper-cli.rs`. The agent does not get it, as it names a file. `described` in `src/not_called.rs` is **the only reader** of OpenAPI, of a captured document too; `src/not_called/requests.rs` makes a request of its examples and follows no `$ref` out of the document |
| Saving requests as a HAR file | `src/export_har.rs` (the file, which goes out as it is made: never more than `AT_ONCE` rows in memory, and its `comment` counts what is not in it), `clean` in `src/report.rs`, which leaves out a body that it cannot search, `filters_of` in `src/api.rs`, so that a file has the rows of the list. What Sniper needs of a file of its own and HAR has no field for is `_truncated` and `_compressed` in `src/import/har.rs`. `saveAsHar` in `web/app.js`, `capture http export` in `src/bin/sniper-cli.rs`. The agent never gets one with sign-ins, by the route, nor `--out` |
| Hosts that were not read | `src/unread.rs` (the reasons, and what counts as read), `serve_connect_tunnel` and `serve_https_mitm` in `src/proxy.rs` (they give the reason to the CONNECT row), `showUnreadHosts` in `web/app.js`, `capture http unread` in `src/bin/sniper-cli.rs` |
| Intercept queues | `src/intercept.rs` |
| The handshake and the frames of a WebSocket | `open_upstream_websocket` in `src/proxy.rs` sends the headers that it is given, for the relay and for a WebSocket tab (`src/ws_replay.rs`); `settle_upgrade` in `src/as_written.rs` is all that Sniper changes in them, with a note of each. `relay_websocket_session` in `src/proxy.rs`, `src/ws_pings.rs` (a ping goes to the other side; the library would answer it) |
| Replace rules | `src/match_replace.rs`: `applying_to` leaves out those for another host or path before anything asks what the rules need. A field that narrows a rule must be written as off for an older version, as `has_address` is, or that version runs the rule everywhere. The editor is `syncMatchReplaceEditor` and `renderMatchReplaceRules`, and `replaceAtInResponse` fills in a rule from a response (`web/app.js`) |
| A Replace rule that is a script, and where a rule is used | `src/script.rs` (the engine: a thread for each script, its limits, and `Done`, all that can come of a call), `src/script/prelude.js` (what the code of the person finds there; a line in an error is one of that code), `run_on_request` and `run_on_response` in `src/match_replace.rs`, which run a script at its place in the list. Whether a rule is for an answer goes by the path that was sent, and for a script also by the one that came (`applying_to_answer`), since its own `onRequest` can have changed it. A rule says by `used_in` which of `UsedIn` it is for, and `used_in` of `SentFrom` in `src/proxy.rs` which one a request is of: a new sender needs its place there. What a script replies is no answer of a server, so only the proxy and a send of Replay take it (`AnsweredByRule`), and all else gets an error. Either field is off for an older version, by `is_placed`, and `placed_enabled` says what it is. The text of an error can have a part of the message: it goes into the row, never into the event log (`log_rules`). `test_match_replace_rule` in `src/api.rs` runs one rule on a row and sends nothing. An answer without a length keeps the client waiting for `HOLD_READ_WAIT` (`src/proxy.rs`) where scripts alone need all of it, and then goes on without them (`script_left_out_note`). On the agent's card a script is shown in full, by `script_change` in `src/agent/acts.rs`: nothing may be cut there, nor the place of a rule left out. What the agent knows of scripts is in `CONTENT` (`src/bin/sniper-cli/actions.rs`). `script_rule`, `with_script` and `replace_rule_row` in `src/bin/sniper-cli.rs` are behind `auto-replace add-script` and `list --summary`. The editor is `web/script-rule.js` (its first code, the examples, the words of a refusal and of a test) with `renderRuleCode`, `testMatchReplaceRule` and `openRuleTest` in `web/app.js`; a test is shown in the window of Compare. `tests/script_rules.rs` has the servers, runs each example and the code in the guide, and has a measurement |
| A right-click menu | The static ones in `web/index.html`. An entry with `data-menu-group` stands for those in the element after it, which `onMenuGroupClick` in `web/app.js` shows in the place of the menu: a new check of a request goes in there. `tests/menu-groups.test.cjs` holds the menu of a request to twelve entries |
| The Logger: what it says, where a row leads, and the dot on its tab | `EventAbout` and `push_about` in `src/event_log.rs` (the callers name the screen and the item); `eventLogRows`, `eventLogNode`, `drawEventLog` and `openEventLogEntry` in `web/app.js`. A new source needs its name in `EVENT_LOG_PLACES`, a new screen its name in `EVENT_LOG_LEADS`. The dot (`renderEventLogNews`) leaves out what the `proxy` source says: a browser's own requests fail all day. It counts what was said since Sniper started, before the window too (`started_at` in `RuntimeInfo`). The list is drawn only while it is on screen |
| TCP and UDP relay, its history, intercept and replay | `src/tcp_capture.rs`, `src/tcp_capture/history_io.rs`, `src/tcp_capture/journal.rs` (what open connections read, saved while they are open), `web/tcp-capture.js`; its listener form sits in Capture ▸ Settings (`web/index.html`); CONNECT tunnels reach it from `serve_connect_tunnel` in `src/proxy.rs`; `sniper-cli tcp` in `src/bin/sniper-cli.rs`. Which session a change reaches, and when a session's listeners run: `tcp_session` and `change_tcp_listeners` in `src/state.rs`; the list's `tcp:9000` token is `SessionActivity.tcp` (`src/session.rs`) drawn by `sessionSidebarRow` (`web/app.js`) |
| Frontend | `web/app.js`, `web/index.html`, `web/styles.css` |

Changes that must land in more than one place:

- **A new history column** needs `HISTORY_COLUMN_DEFS` in `web/app.js`, the sort
  key whitelist in `validate_transaction_sort_key` (`src/api.rs`), *and* the
  `value_parser` list in `src/bin/sniper-cli.rs`. Miss the second and sorting
  returns 400; miss the third and the CLI rejects a key the UI offers.
- **A new API endpoint** usually wants a `sniper-cli` subcommand too. The CLI is
  how automation and AI agents drive Sniper; an API-only feature is invisible to
  them. The Agent panel's agent gets the new subcommand by itself. A write is
  refused to it until `read_act` (`src/agent/acts.rs`) says what its card shows.
  If the route reads by an id what the card is about, put that in `Act::reads`
  and ask `is_as_allowed` once the route has read it: it can have changed since.
- **A new screen or tab** needs a name in `SCREENS`
  (`src/bin/sniper-cli/actions.rs`) and in `AGENT_SCREENS` (`web/app.js`), so
  that the agent can go there, and `data-goes-on` on what it is for: `goOnHere`
  puts the focus there when something leads to it.
- **A screen that changes without an act of the person** (the agent shows it, a
  session or a rule is deleted elsewhere, a held message leaves by itself) calls
  `letGoOfKeys` (`web/app.js`), or what somebody types goes on in the field that
  took the place of theirs. Call it before anything is awaited: it also stops
  `goOnWhereLed`, which gives the new screen the focus, or its editor the caret.
- **Scope semantics** are shared by the history filter, intercept, and the site
  map. Change `src/scope.rs` and all three follow.
- **A new way for a session to send** must go through
  `UpstreamProxy::connect` or ask `UpstreamProxy::check_destination` for the
  host it is about to reach, again after each redirect. A session can block
  what is outside its Scope, and a way that does not ask sends past that.
- **A session has one writable context.** A session port holds it, and every
  API write to that session resolves to the same `Arc`
  (`AppState::session_port_context`). Do not load a context for a session
  another way: a second one on the same directory shows another request's body
  with no error. This is also what lets a session be written while work runs
  in it; no check refuses such a write. A context is loaded from the session's
  files by `AppState::load_session_files` alone: it lets one load of a session
  end before the next starts, and a load runs on after its caller is gone.
  A session that is only read gets a context apart. Either kind has all the
  session's records in memory. One that does not receive goes 10 to 20 minutes
  after its last use, unless somebody holds it (`drop_if_unread` and
  `drop_unused_session`, `src/state.rs`): hold the context, not a part of it,
  for as long as work runs, and keep nothing in it that its files lack.
- **A session's relay listeners run while it receives.** They start where a
  session starts to receive (`start_saved_tcp_listeners`, activation,
  `open_session_port_as`, `resume_after_cancelled_shutdown`) and stop where it
  stops (activation, `finish_closing_session_port`, shutdown). A new way for a
  session to receive must do both. A listener that ran in a session nothing
  reaches would have nothing to stop it, and a delete would not wait for it.
- **A move of the proxy holds new requests.** While the session it leaves
  ends its work, a switch has `main_listener_gate` (`src/state.rs`) to itself,
  for 300 ms at a time. Whatever comes in at the main listener gets its session
  from `session_with_proxy_owner`, which announces the work before it lets go
  of the gate. Read the active session another way there, and a move misses the
  request: its row goes to the session that was left.
- **A window shows a session; it does not follow the active one.** In
  `web/app.js`, `state.activeSession` is the session on screen and
  `state.viewedSessionId` the one the next load shows. Read and write by
  `session_id`, and do not send `expected_active_session_id`. `sessionFeed(id)`
  says how traffic reaches a session; ask it, not `session.active`, before
  offering an action the server refuses for a fed session.
- **What `sniper-cli` can change in a session's row** must be in the activity
  rows (`SessionActivity` in `src/session.rs`). A window asks for those every
  few seconds and reads the list again only when a row differs from it
  (`applySessionActivity` in `web/app.js`). The name and the group are
  compared; a field in the list alone shows its old value until a reload.
- **A new workspace section** must also be adopted in `adoptExternalWorkspace`
  (`web/app.js`). The app saves the whole workspace at the revision it last
  adopted, so a section it does not adopt puts back what another writer, such
  as `sniper-cli`, just saved there. Sequences are no part of it: `events` in
  `src/api.rs` says `sequences` when they changed, and `refreshSequences` reads
  them.

## 5. Persistence invariants

This is the most dangerous area in the codebase. A session is spread across
several files under the session's storage directory:

| File | Holds |
| --- | --- |
| `snapshot.json` | Session metadata, and every WebSocket with its frames, which no other file but the journal has. Those and the Fuzzer's attacks stand first: a save where none changed copies the start of the file and writes the rest (`write_snapshot` in `src/session.rs`) |
| `state.json` | Small, frequently-changing components. The workspace is in it only while `workspace.json` is missing or older (`write_state` in `src/session.rs`) |
| `workspace.json` | UI workspace: replay tabs, layout. `snapshot.json` has a copy, as old as the last full save, for when this file is damaged |
| `fuzzer.json` | The Fuzzer's attacks with their results, written only when one changed (`write_fuzzer_attacks` in `src/session.rs`). A version before 0.5.2 does not read it: it lists none of these attacks and keeps its own in `state.json`, and a load puts the two together. `snapshot.json` has a copy, as for the workspace |
| `transactions.ndjson` | Captured transactions, one JSON object per line. After a blank line come those that later saves added; the last line with an ID and a number counts |
| `transactions.meta.ndjson` | The same records without bodies — the load path. `transactions.meta.next.ndjson` is that of a file about to be put in place; a load takes the one that fits |
| `transactions.journal`, `websockets.journal` | Append-only, compacted on size |
| `tcp-history/` | A file for each relayed connection, written when it opens and when it ends. An older version records nothing while it finds a file in there that it does not know |
| `tcp-history.journal` | What the open ones among them have read, a line for each that changed, once a second (`src/tcp_capture/journal.rs`). It counts only for a connection whose own file says that it is open. The next load puts it in those files and deletes it |
| `agent.json` | What was said in the Agent panel (`src/agent/kept.rs`). A line of a new kind makes the whole file unreadable for an older version, so a new line is a `Step` with one more field. One that cannot be read is kept as `agent.unread.json` |
| `agent-pictures/` | The pictures the person put beside a message, a file for each (`src/agent/pictures.rs`). `agent.json` names them, and one it no longer names is deleted with its next save |
| `agent-files/` | The files of the conversation, in the same way (`src/agent/files.rs`) |
| `sign-ins.json` | The sign-ins saved from the session, values included (`src/sign_ins.rs`) |
| `definitions.json` | The endpoints of the API definitions that were imported (`src/import/definitions.rs`), read when Not called is opened |

A change to the small components (settings, rules, the event log) is saved
with `AppState::persist_session_state_mutation_locked`, which writes
`state.json` alone. The full save is for journal compaction, shutdown and purging
deleted traffic. A session that stops receiving, by a switch or the close of its
port, gets `AppState::persist_what_journals_lack`: agents switch every few
seconds, and its journals have the traffic. A full save leaves
`transactions.ndjson` alone when nothing changed and adds new, finished and
annotated rows to its end (`prepare_transactions_save` in `src/session.rs`). The
line of a row that was removed becomes spaces, and once a quarter of the file is
of no use it is written anew, which takes seconds on a large session.
A settings change must not go through it, nor anything a journal already holds,
such as a WebSocket frame.

The invariants:

1. **Bodies live on disk and are read back by byte offset.** A record in memory
   may carry a `BodyLocator { offset, len }` instead of its body. Any code that
   rewrites `transactions.ndjson` moves every offset, so it **must** return the
   new locators and hand them to `TransactionStore::adopt_written_locators`.
   Skip this and opening a record silently shows another request's traffic —
   no error, no crash, wrong data.
   A save keeps the lines of rows that have a locator, so an edit of such a row
   must drop the locator or put the row in `StoreInner::annotated`
   (`src/store.rs`), which carries its annotations over and nothing else.
2. **Every write is atomic**: temp file, fsync, rename (`write_json`,
   `TempJsonFile` in `src/session.rs`). Do not write in place.
3. **Never fsync on the proxy runtime.** A large session takes seconds to
   persist. Blocking inside a tracked proxy task keeps the session permanently
   "busy" and blocks session switching. Use `spawn_blocking`, or the debounced
   `SessionContext::schedule_state_persist`.
4. **The workspace uses optimistic concurrency** — `revision` plus
   `client_id`/`client_version`, gated by `can_replace_snapshot`
   (`src/workspace.rs`). A client that has not finished loading must not commit;
   an empty snapshot that would discard stored replay tabs is rejected server
   side. Both guards exist because a real session lost every replay tab.
5. **Retention trims, it does not drop.** Hitting a cap must not discard
   captured traffic.

When you touch this layer, test across a restart. Most of these failures are
invisible until the process comes back up.

## 6. Frontend conventions

- Vanilla JS, no framework, no bundler, no `package.json`. Keep it that way
  unless there is a strong reason.
- `web/app.js` is large and organised by feature area. Match the surrounding
  style rather than introducing a new one.
- Rebuild after every frontend edit (see §1).
- **Watch out for omitted fields.** Many structs in `src/model.rs` use serde's
  `skip_serializing_if = "Option::is_none"`, so a cleared value is *absent* from
  the response rather than `null`. Merging with `Object.assign` then keeps the
  stale value. Reset such fields explicitly when merging a summary.
- The intercept editors round-trip a request through text and parse it back.
  That normalises headers and can rewrite `Content-Length`, so the server cannot
  tell an edit from a re-parse. The client reports whether the operator actually
  changed anything.

## 7. Security posture

Sniper is a security tool that holds other people's traffic. Treat that
seriously.

- **A loopback bind skips authentication; anything else must not.** Loopback is
  the default and needs no auth because only this machine can reach it. Binding
  the UI anywhere else turns auth on: `UiAccessControl::for_listener`
  (`src/api.rs`) mints a one-time bootstrap token plus a session token, and
  `remote_ui_auth_guard` rejects every request that is neither from this host nor
  carrying the session cookie. A request from this host counts only when it
  also names this host, `localhost` or one of its addresses: a page of another
  site in a browser here comes from this host too, under a name it has led
  here. Nothing validates the bind address itself, so that
  guard is the only thing standing between a remote listener and someone else's
  captured traffic. Do not remove it, and do not add a path that bypasses it.
  The proxy is one when it listens beyond loopback, since its own connection to
  the UI comes from this host. For a client on another machine it refuses
  requests and tunnels to every port Sniper listens on: the UI, the proxy
  itself, and the ports the browsers Sniper opened are driven through, at any
  address of this machine and under any name (`remote_client_targets` in
  `src/proxy.rs`). A new port that Sniper listens on belongs in that list:
  `OwnListeners` (`src/session_ports.rs`) holds the UI, the proxy listener and
  every open session port, and each guard reads it. It gives two lists. What
  another machine is refused (`refused_to_remote`) keeps a listener's address
  while that listener is down, because the connections it accepted live on.
  The loop guards (`proxies`, `all`) leave it out then. Tell the guards an
  address before anything listens on it (`announce`). A relay listener's port
  is kept apart (`relays`): it is often the port of the service it relays, 443
  for one, so another machine is refused it only where the target is this
  machine, and a name on it is looked up (`remote_client_reaches_relay`).
- **Never log captured traffic content** — bodies, headers, cookies, or tokens —
  into event logs, error messages, or temp files.
- **Never put a real hostname in a test fixture, UI placeholder, or example.**
  Use `example.com`. Fixtures are public the moment they are pushed; this
  repository has already had to walk one back.
- No hardcoded secrets, obviously. There are none today; keep it that way.

## 8. Releases

Version work happens on a branch (`release/0.2.9`), not on `main`.

1. Bump `version` in `Cargo.toml`, then `cargo update -w` to sync `Cargo.lock`.
2. Merge to `main` and push.
3. Build the macOS artifacts from a clean worktree at `origin/main`:

```bash
PATH="$HOME/.cargo/bin:$PATH" ALLOW_ADHOC_RELEASE=1 DMG_ARCH=universal \
  ./packaging/macos/release-macos.sh
```

4. Tag `vX.Y.Z` (lightweight, at the released commit), push the tag, and publish
   with `gh release create` attaching `dist/Sniper-X.Y.Z-universal.dmg` and its
   `.sha256`. Use `--title "vX.Y.Z"` and start the notes with
   `## What's changed`, followed only by the subsections that apply in order:
   `### New`, `### Changed`, `### Security`, `### Bug Fixes`, `### Packages`,
   and `### Full Changelog` (`https://github.com/sm1ee/Sniper/compare/vPREV...vX.Y.Z`).
5. The Windows and Linux packages attach themselves. Pushing the tag runs
   `.github/workflows/windows.yml` and `.github/workflows/linux.yml`, which
   build their packages and wait up to fifteen minutes for the release to appear
   before uploading them: the Windows `.zip` and `-setup.exe`, and the Debian
   `.deb` and `.tar.gz` with the build manifest and the runtime check's
   `-runtime-PASS.json`, each with its `.sha256`. Create the release in step 4
   within that window; if a job gives up, download its artifacts from the run
   and attach them by hand.
6. Update the Homebrew cask. `packaging/homebrew/render-cask.sh` fills the
   version and the DMG's SHA-256 into `packaging/homebrew/sniper.rb`; write it to
   `Casks/sniper.rb` in a clone of `sm1ee/homebrew-tap` and commit it as
   `sniper X.Y.Z`. Until then `brew install --cask sm1ee/tap/sniper` installs the
   previous release, which then updates itself.

Every package ships a `.sha256` in the `<hash>  <filename>` form, so a
downloader can check any of them with `shasum -a 256 -c`. Releases are ad-hoc signed,
which makes that checksum the only integrity signal a downloader gets — do not
drop it.

`packaging/windows/release-windows.ps1` is the Windows counterpart of
`release-macos.sh`: same version, worktree, `origin/main` and duplicate-tag
gates, then `make-zip.ps1`, then it verifies the recorded checksum and that all
three executables are in the archive. Run it on a Windows machine to produce a
publishable archive outside CI. CI runs it on every push with
`ALLOW_ADHOC_RELEASE=1`, so the release path is exercised continuously rather
than only at release time.

Two constraints worth knowing:

- **The DMG must be universal** (`arm64` + `x86_64`). Updater clients from
  v0.2.4 pick the newest DMG without checking architecture, so a single-arch
  release would hand an Intel binary to an Apple Silicon machine. The release
  script enforces this.
- **Releases are currently ad-hoc signed**, not Developer ID signed or
  notarized, which is why `ALLOW_ADHOC_RELEASE=1` is needed. That flag also
  skips the clean-worktree, origin/main and duplicate-tag checks — verify those
  by hand. Moving to real signing needs a Developer ID certificate plus
  `APPLE_ID`, `APPLE_TEAM_ID` and `APPLE_APP_PASSWORD`.

### Testing the desktop app on macOS

`cargo run --bin sniper-desktop` is fine for most work, but anything involving
the window itself — menus, full screen, code signing, the self-updater, TCC
prompts — only behaves correctly from a real `.app` bundle. Build one and keep
it somewhere stable (`~/Desktop/Sniper.app` is the convention here):

```bash
./packaging/macos/make-app.sh          # writes dist/Sniper.app
mv ~/Desktop/Sniper.app ~/Desktop/Sniper.app.prev
ditto dist/Sniper.app ~/Desktop/Sniper.app
rm -rf ~/Desktop/Sniper.app.prev
```

- **Use `ditto`, never `cp`.** `cp` does not preserve the bundle's extended
  attributes and breaks the code signature.
- **Swap by rename** as above. Overwriting a bundle whose executable is
  currently mapped can crash the running app; renaming leaves it alone until the
  user quits.
- `Contents/MacOS/Sniper` must be the **`sniper-desktop`** build. `make-app.sh`
  does this correctly; hand-assembling a bundle with the headless `sniper`
  binary produces an app that starts a server and never opens a window.

## 9. Conventions

- `cargo fmt` before committing. No warnings introduced.
- Comments explain **why**, not what. The existing code documents the reasoning
  behind a decision — the failure it prevents, the alternative rejected. Match
  that. A comment restating the line below it is noise.
- Commit messages: imperative one-line subject describing the behaviour change
  ("Stop discarding captured traffic"), then a body explaining the cause and the
  fix. Look at `git log` for the register.
- Prefer fixing the shared function over guarding each caller.
- Don't add a dependency for something a few lines can do.
