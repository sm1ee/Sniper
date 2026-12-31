# Passive scanner configuration

<!-- {% raw %} so that Pages shows two braces as they are -->

The `scanner` commands manage the passive checks on captured response body
previews and on request and response headers. They send no traffic, and pass
over what a browser sent by itself, such as a request for an update, unless the
Scope names its host. A change applies to traffic processed afterwards and keeps
existing findings. **Rescan** in Findings applies the current rules to retained
history and replaces the session's findings.

## CLI

```bash
sniper-cli scanner config get
sniper-cli scanner custom list --session-id <session-uuid>
sniper-cli scanner custom get --id example-header
sniper-cli scanner config set-enabled --enabled false --dry-run
sniper-cli scanner config set-enabled --enabled false --yes
sniper-cli scanner builtin set-enabled --id header --enabled false --yes
sniper-cli scanner custom create --file rule.json --dry-run
sniper-cli scanner custom create --file rule.json --yes
printf '%s' '{"enabled":false,"description":""}' | sniper-cli scanner custom update --id example-header --stdin --yes
sniper-cli scanner custom delete --id example-header --yes
```

Every write needs `--yes`. `--dry-run` validates the JSON offline, so it cannot
check whether an ID exists. `--session-id` reads or edits an inactive session
without switching to it.

## Rules

`custom create` takes one complete rule with a stable ID:

```json
{
  "id": "example-header",
  "name": "Example header marker",
  "enabled": true,
  "target": "response_header",
  "header_name": "X-Example",
  "pattern": "example-marker",
  "severity": "info",
  "category": "example",
  "description": "Synthetic passive marker."
}
```

- `target` is `response_body`, `response_header` or `request_header`.
- `severity` is `info`, `low`, `medium`, `high` or `critical`.
- `pattern` must be a valid Rust regex.
- `header_name` defaults to `""`, which makes a header rule search every
  captured header.
- Body rules see the stored preview, which may be truncated.
- A rule field holds at most 64 KiB of UTF-8; a config holds at most 250 custom
  rules and 4 MiB.

`custom update` takes a non-empty partial rule without `id`: omitted fields
stay, `false` disables, and `""` clears optional text. Unknown fields, nulls,
blank IDs, names or patterns, and empty patches are rejected. `get`, `update`
and `delete` match the exact ID, and `create` rejects a duplicate ID. Writes
keep custom rule order and unrelated settings. Stored patterns and text can hold
sensitive values, so review `list` and `get` output before you share it.

## One finding for one cause

A host has one finding of a kind, such as a missing header, whatever the number
of its pages. A key, a JWT or an API description that several hosts of a site
give out is one finding too. Its description ends with **Also at**, which lists
up to 20 of the other addresses, and **In scope only** keeps it while one of
them is in Scope.

A password that stands beside its name, such as `"password":"…"`, is one finding
for each password, **Password detected in response**, and its evidence has the
password as it was captured. One that a page shows in a sample is **Low**, and is listed
beside that of an API which gives the same one out. The passwords of a table, a
list of settings, a form, XML, a command or a source map are one finding for all
of them in an answer, on however many pages of the host they stand, and it keeps
their name and not the password. The pages of an exported table are one finding.
An address that answers with another password each time has at most three of
either kind.

A severity says what the captured traffic shows. What is only a hint, such as a
missing header, an internal address or a JWT without `exp`, is **Info**.

## JWTs signed with a known secret

The `jwt` rule also tries a list of secrets on the HS256, HS384 and HS512 tokens
it sees: the empty secret, the examples of jwt.io and of common libraries and
frameworks, defaults that servers ship with, and plain words. Each is tried as
text and as Base64. Nothing is sent. A match is one **High** finding for each site
and secret, with the secret in it. To use one, paste the token into **Tools ▸
JWT**, edit it, and enter the secret as the **Signing key**: **Sign** gives the
token with a new signature.

The list is tried once for a host, algorithm, key ID and issuer until Sniper
restarts, and **Rescan** tries it again. Of the requests you send from Sniper only
the response counts, since a token in them can be one you signed. For the same reason
a token does not count when the server answered it with an error, or led to a sign-in.

## JWTs that nobody signed

A request with a JWT that nobody signed (`alg: none`, or an empty signature) is
compared with the earlier ones like it, yours from Replay too:

- **High**: it got the very data that the signed token got, and the same request was
  refused without any token.
- **Low**: any other answer but a refusal, a page of HTML too, since many are the same
  for everybody. **Check token…** on the signed request tells. An empty signature is
  listed only where it got the answer of the signed token.

`alg: none` in a token that the server itself gives out is **High**. One in a text, such as
an article or the example of an API description, is **Low**.

## Input that comes back unescaped

The `input` rule compares what a request sent with the HTML it got. Send `x"<b>`
in a field, a Replay tab or a Fuzzer list, and a **Medium** finding such as
`q comes back unescaped` names each parameter that the page has as it was sent,
where a browser reads the `<` as markup or the quote ends the attribute or the
script string around it. There is one for each endpoint and parameter. Values are
read from the query, a form or JSON.

A value that comes back harmless is no finding, nor is text that an earlier page
of the endpoint had without the parameter. A quote sent alone, as each page has
some, counts only against such an earlier page. A field that is meant to take HTML,
as a page editor's is, gives one too. Pages over 1 MiB are not read.

## Sign-in links sent to another site

An analytics script sends the address of the page it is on. On the way back from
a sign-in, or on the page of a reset mail, that address has a code or a token in
it. The `auth` rule reads the query, the `Referer`, and the form or JSON of each
request to another site, and `Sign-in link sent to another site` is a **Medium**
finding for the site that gets such an address of a host in Scope. The evidence
names the parameter and the page, without the value. The identity provider, hosts
in a Scope that you set, and requests you send from Sniper do not count.

## Errors of the server

The `error` rule names the debug page of Django, Werkzeug, Laravel, Symfony,
Rails and ASP.NET, a stack trace of Node.js, Go, Ruby, PHP, Java, .NET and
Python, and an error of a database or a template engine such as Jinja2 or Twig.
An error that names none of these counts by its form: what a database says, the name
of a class, or the file that failed and its line (**Low**). A page that was served
counts only when the request sent a sign that breaks a query or a template, such as
`'` or `{{`, or when the error stands before, after or at the end of the page: an
article quotes these errors too. One in a comment of the page counts.

A parser of XML that could not open the address of an entity or a DTD, and names the one that
the request sent, is **Medium**: it read the `DOCTYPE`, so it may open others (XXE). The words
of libxml2, Java and .NET count, and only with that very address.

An error that an answer keeps as data is none of the server's: the line of a log, an
issue, a job, a test, the run of somebody's program, a row of a table, or a message of
the app in a language. An object that says itself that something failed counts, and so
does what a tool of MCP says of its own failure.

The pages that a server keeps for its developers are one finding for each host, such
as the trace of ASP.NET, Telescope, Horizon, Hangfire, Sidekiq, Flower, Druid, HAProxy
and the profile of a Go server. A console that runs commands, such as the script console
of Jenkins or that of a Cisco device, is **High**, and a report of code coverage **Medium**.
The index of Spring Boot Actuator with `health` and
`info` alone is none.

## Keys, passwords and personal data

The `disclosure` rule knows the keys of more than fifty services by their form. An
AWS key ID counts only with its secret beside it, and the temporary credentials
that Cognito gives an app are **Low**. A Korean resident registration number is
told by its date and its last digit; one is **Medium**, those of more people are
**High**, and the finding does not repeat it. The numbers given out since October
2020 have no such digit and are not found. A date since then, or one that makes somebody
a hundred, is taken for that of an order. The `jwt` rule names the claims of a
token that hold a password, a key or a password hash.

A password is found by its name, also where a settings API has the name in one field and
the value in another, in a form that shows the one it was saved with, in a CSV or a table
like it whose column says so in one of a dozen languages, and behind the option of a
command in the log of a build (`mysql -p…`, `curl -u …`, `sshpass -p …`). A table in an
HTML page is not read. A place such as `os.environ["DB_PASSWORD"]`, the ARN of a secret
and a stand-in such as `(unchanged)` or `--secret-value--` are none. Nor is what an
answer of 400 to 499 says of a password that the request sent, such as `too_short`. A
code or a reset link that belongs in a message to the person is **High**, but not the
token that the server gives to whoever sent the right code.

## Source code and files that a server gives out

The `info` rule lists what a server should run or keep:

- **Source code**: PHP, JSP, ASP, ColdFusion and Ruby templates by their tags, also
  as `highlight_file` prints them; Python, Ruby, Perl, Java, Kotlin, Scala, C#,
  Visual Basic, Go, Node.js, Lua, Elixir, Clojure, Erlang, Swift, Rust and shell scripts
  by the name of the file and a line that only code of a server has. An example for
  beginners has none. Where a value of the request left its folder (`../`) or begins at
  the root of the server, any line of the language is enough, of TypeScript as well.
- **Files of the system**, and what a command printed: `/etc/passwd`, `/etc/shadow`,
  `win.ini`, `boot.ini`, `/proc/self/environ`, the answer of `id`, and an object of
  Python that a template expression in the request asked for, such as `{{config}}`. The
  result of a sum, such as `{{7*7}}`, is for **Check inputs**. The same for what the
  request reached behind the server: the metadata of a cloud, Redis, Elasticsearch or a
  cluster.
- **Files with a login**: `.env`, the settings of Spring, ASP.NET and Rails, the
  `master.key` of Rails, Docker Compose and Kubernetes files, Terraform state,
  the logins of npm, Docker, Git, AWS and a database, the settings of Redis, a
  mail server or a VPN, the keys of PuTTY and KeePass, a table with a column of
  passwords, the settings of a firewall, a router or a switch, and the history
  of a shell or of vim. A value that stands in for one, such as
  `${DB_PASSWORD}`, or that SOPS has encrypted is no login.
- **The app itself**: a repository, a `.war`, `.class`, `.dll` or `.pyc` file, a
  database or a dump of one, an archive of the site, a log, and a copy that an editor
  left. A dump with no person and no login in it is a data set for a course.
- **What the app is built from**: its packages and its deployment files, **Low**.

A file that the request asked for is **High**, and the finding names the value that
brought it: `?file=../index.php`, also where the answer has the file in a string of
JSON, or in Base64 because of `php://filter`. The rule reads that Base64.

A page, a README, a chat or a pull request that shows code as an example is none of
these, nor is a file of a code host or a package registry. The same line in an
article about Linux is no `/etc/passwd`: in a page the request must have asked for
it. **Copy report** has nothing of the body of such an answer.

Where [Check inputs](../guides/http-debugging.md#checking-the-values-of-a-request) or a
**Retest** of its finding brought `/etc/passwd`, `win.ini` or an open redirect, that
finding stands alone. A redirect to the OAST server is listed, as the check does not
look for one. An address that the check made up is no **Credentials in URL**.

## Files, storage and hosts left behind

A file is known by its address and by how it begins, so a server that gives its
home page for every address causes no finding. The `info` rule also names a source
map that has the code of the app, with one finding for the secrets that this code names,
a GraphQL server that suggests the names of
fields, a Firebase database that answered without a sign-in, a bucket whose access
list lets anyone write, and a host that leads to a service, such as Amazon S3 or
GitHub Pages, where nobody has it any more.

`Links to different files have the same signature` is **Low**: whoever has one such link
can try the path of another file with it. Only documents and tables count, such as `.pdf`
and `.csv`, and only where nothing but a time stands beside the signature: any other value
can say how far it reaches, as a folder, a policy or a container of Azure does. Forms and
pages of one document are not listed.

## Who else gets it

The `auth` rule looks at answers to signed-in requests:

- `Answer for one person from a shared cache` is **Medium**: the answer sets the
  cookie of a session or has an email address, a phone number or a date of
  birth, and `X-Cache: HIT` or `Age` says that a cache had it.
- `Personal data behind a number that can be counted up` is **Info**: the answer
  has the same, and its address has a number, as `/users/42` does. Check access
  sends it with your other sign-ins.
- `Personal data in a script that another site can load` is **Medium**: the answer
  is a call of the function that the address names, as `?callback=show` does.

The `cors` rule lists an answer that lets the Origin of the request read it with
credentials, as **Low**. It is **Medium** where the answer has personal data and no
page of that site sent the request, which `Referer` and `Sec-Fetch-Site` tell: you
put the Origin in, and the server took it.

A WebSocket that opened for a page of another site, with a cookie that signs in, is
**Low** there as well. The site may be allowed on purpose: **Try as another site…** in
the menu of the finding shows whether any site may. One with a token in its address or
its subprotocol is not listed, nor is one that Sniper sent.

The `auth` rule also reads the first request of an OAuth sign-in: one without `state`, PKCE
or `nonce`, one that goes back over HTTP, and one that returns the token in the
address. `Sign-in code sent to another site` is **Medium**, or **Low** with PKCE: a
browser took the `code` that had come back to the `redirect_uri` of a captured sign-in
to another site, with the same `state`. A script that hands the code on does not count,
nor do the identity provider and hosts in a Scope that you set. Requests you send from
Sniper do not count.

## `call` operations

The operations are `scanner.config.get`, `scanner.config.set_enabled`,
`scanner.builtin.set_enabled`, and `scanner.custom.list`, `.get`, `.create`,
`.update`, `.delete`. `create` takes a nested `rule`, and `update` takes `id`
and a nested `patch`. Either can take `file` or `stdin: true` instead, but not
both. The outer `--input` also takes `@file` or `-` for stdin; do not combine
`--input -` with `stdin: true`.

```bash
sniper-cli call scanner.config.set_enabled --input '{"enabled":false}' --dry-run
sniper-cli call scanner.custom.create --input '{"file":"rule.json"}' --yes
sniper-cli call scanner.custom.update --input '{"id":"example-header","patch":{"enabled":false,"description":""}}' --yes
sniper-cli schema input scanner.custom.update
sniper-cli examples scanner.custom.create
```

## Output and conflicts

`config get` returns the config with `session_id`, `config_token` and the
built-in rule IDs and names. `custom list` and `custom get` return the rule
array or object. With `call`, the result is under `data` and the session ID in
`meta.session_id`.

A write reads the selected config and its `config_token`, changes only the
requested part, and saves it with one compare-and-swap. A stale config or a
changed active session returns 409, and a missing precondition returns 428.
Neither is retried, so read the config again before you retry. A write returns
`session_id`, `config_token`, `changed` and, where it applies, `id`. A request
that changes nothing returns `changed: false` without saving.

## API

`POST /api/scanner-config` needs complete `enabled`, `rules` and `custom_rules`
fields plus `expected_config_token` from the session's latest GET. It returns
`200` with the saved config.

<!-- {% endraw %} -->
