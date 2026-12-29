# reqwest raw request-target patch

Sniper vendors the crates.io `reqwest` **0.12.28** source package because its
public URL-based API normalizes literal and percent-encoded dot segments before
sending them. A testing proxy must preserve the accepted wire path and query.
Changing escaping is not an equivalent fix.

## Provenance

- Registry package: https://crates.io/crates/reqwest/0.12.28
- Upstream repository: https://github.com/seanmonstar/reqwest
- Original `.crate` SHA-256:
  `eddd3ca559203180a307f12d114c268abf583f59b03cb906fd0b3ff8646c1147`
- The package's `.cargo_vcs_info.json` records revision
  `ef2768a823b28bf00e23e218e034be035b08d770` and `dirty: true`; the published
  registry archive and its checksum are the authoritative comparison source.
- Original dual MIT / Apache-2.0 licenses, README, manifests and source are
  retained. Cargo's local registry-install marker/checksum files are omitted.

## Local changes

Six files differ from the published source, `src/answer.rs`,
`src/as_written.rs` and `src/held.rs` are added, and each place is marked with
`Sniper`: `src/async_impl/request.rs`, `src/async_impl/response.rs`,
`src/async_impl/client.rs`, `src/connect.rs`, `src/error.rs` and `src/lib.rs`.

### The target

`RequestBuilder::raw_path_and_query` accepts a typed
`http::uri::PathAndQuery` whose path must start with `/`. It stores a private,
cloneable extension together with the URL at configuration time. At execution,
the URL must still match; changing URL/query afterwards fails before dialing.
The hook replaces only the validated URI's path/query, after existing URL
scheme and authority validation and before reqwest's existing middleware.

Retries clone the raw URI. Redirects construct their own URI and do not reuse
the override. Sniper disables redirects for forwarding and Replay. TLS,
certificate validation, proxy authentication/bypass, DNS overrides, HTTP/2,
connection pooling, timeout and response handling are unchanged. Response URL
metadata remains normalized; Sniper's history retains its own raw target.
Existing path validation still rejects controls, whitespace and fragments
before constructing the URI. `//` is a valid origin path and cannot change the
URI authority here. CONNECT handling is separate.

`RequestBuilder::raw_authority` takes the URL's host with its port written out,
where that is the scheme's own: a URL leaves `:443` out, and grpc-go sends it.
Anything else, userinfo too, fails before dialing, unless the client has a server
that it `connects_to` (below). Over HTTP/2 it goes out as `:authority`. The server
that is dialed, its name in TLS and the `Host` that hyper writes over HTTP/1.1
stay as they were. Three things do change:

- A DNS override with a port of its own loses it, because hyper-util takes a
  port in the URI first. `dials` (below) does not.
- An HTTP proxy that is asked for an `http` request itself would get the port
  in the request line. The relay leaves the authority alone there.
- The pool keeps `host` and `host:443` apart, each with its own connections.

Sniper opts in only in the two shared streaming/buffered HTTP send paths.
Unrelated reqwest clients keep upstream behavior.

`ClientBuilder::connects_to(server)` leads every connection of a client to
`server`: the connector puts it in place of what hyper-util asks for, before a
proxy, a lookup or TLS reads the name. hyper-util makes `:authority` and the
connection of the same URI, so this is how an HTTP/2 request names another site
to the server it goes to. The authority is set after the proxy's sign-in was
added by the URL, which still has the server. The pool keeps the names apart.
Only the relay and Replay's send path set it, where `Host` names another server
than the one that the request goes to.

`ClientBuilder::dials(dials)` is asked for each connection where it goes: to
another server, or `None` for the one in the URI. Only that changes. TLS asks for
the name in the URI and checks the certificate against it, and a proxy is chosen
for the new server and asked for that one, for plain HTTP in a CONNECT too: a proxy
that reads the request itself goes by the host in it. So the sign-in of the proxy
goes with the CONNECT and stays out of the request. The pool goes by the URI, so a
client is for one set of answers. `Client::dials(uri)` gives the answer again, for
the row. Connect elsewhere sets it on each client of a session, and Replay and the
relay set it where TLS is asked for the name in `Host`.

### The whole request

`ClientBuilder::http1_as_written(request, answer)` is for a client that sends
one request a person wrote. hyper writes a request out of a map of valid names
and values, and corrects its framing; a test of a server is often about what is
not valid. So the connector wraps an HTTP/1 connection in `AsWrittenConn`
(`src/as_written.rs`), which drops the bytes hyper writes and sends `request`
in their place. Everything before and after stays reqwest's: DNS overrides,
proxies and their CONNECT, TLS, timeouts, and reading the answer. `answer` gets
the first 16 KB that come back, for an answer hyper refuses to read. A
connection that ALPN made HTTP/2 is not wrapped. A write that fails is no
error, so that an answer sent before the end of the request is still read.

Only Replay, the Fuzzer and Sequence set it, on a client they make for that one
request.

### The end of a request

`ClientBuilder::hold_writes(holds)` wraps each connection of the client in
`HeldConn` (`src/held.rs`), under `AsWrittenConn`. What hyper writes goes to a
`Holds` of the caller, which says what goes on the wire by now, and sees what
comes back. Sniper keeps the end of a request back with it, until the others that
are to arrive at the same moment are there (`src/at_once.rs`). An error from a
`Holds` ends the connection. A write that fails does not, so that an answer sent
before the end of the request is still read. Only Replay's Send at once sets it.

### An answer that cannot be read

hyper refuses an answer whose head is not clean, and drops what it read of it.
Each HTTP/1 connection is wrapped in `AnswerConn` (`src/answer.rs`), which keeps
the first 16 KB since the last request, and `Error::answer_began()` gives them
for an answer whose head could not be read or did not end. `Response::answer_began()`
gives them for one that was read, with the 1xx that hyper leaves out. Only Sniper's
row shows them. A connection that ALPN made HTTP/2 is not wrapped.

`ClientBuilder::http1_max_headers(max)` passes hyper's own setting on, which
reqwest does not: hyper takes 100 headers.

### The request after an HTTP/1.0 answer

hyper writes HTTP/1.0 on a connection whose last answer was that, adds
`connection: keep-alive`, and leaves out a body that is in chunks. So a connection
is not used again after an HTTP/1.0 answer.

### The case of header names

`RequestBuilder::header_case_of(extensions)` takes the extensions of a request
that Sniper's own hyper server read with `preserve_header_case`. hyper keeps the
names as they came there, in a private type, and writes them so when it finds
that type on an outgoing request. reqwest makes a new request and would drop it.
Only the relay sets it. Over HTTP/2 it changes nothing.

### Trailers

`Response::frame()` gives the next frame of a body, where `chunk()` passes over
the trailers. In them a gRPC server says how a call went.

### A request that its server reset

`Error::reset_by_server()` gives the reset of an HTTP/2 server with its reason,
and a `REFUSED_STREAM` where the server closed the connection and said that it
did not look at a request, by the test that reqwest's own retry has. The relay
passes it on, so that the client knows whether it can send the request again.

## Updating

1. Check upstream security advisories and whether an equivalent supported API
   removes the need for this patch. Never remove the override without wire tests.
2. Verify the new registry archive checksum, retain its licenses, and replace the
   source from that archive. Reapply only the documented changes (or adopt
   the upstream API). Do not modify URL internals or encode the user's target.
3. Update the exact version in the root manifest and lockfile. Avoid unrelated
   dependency changes. Update this provenance and review the complete upstream
   source diff, including redirect/retry ordering.
4. Run `cargo test --release --test raw_request_target_transport --test
   request_as_written --test at_once --test proxy_capture`, the normal
   release suite, and `python tests/raw_request_target_smoke.py target/release`
   against rebuilt binaries. The latter covers running-instance HTTP, HTTPS
   MITM, Replay, capture/wire equality, request bodies/headers, redirects and
   authenticated HTTP/SOCKS chains with bypass. No system trust is changed.

# http request-target patch

Sniper vendors the crates.io `http` **1.4.0** source package because its
`PathAndQuery` refuses bytes that clients send and servers read: `<`, `>` and a
backtick in a path, and `"`, `<` and `>` in a query. curl sends them as they are
typed, so the proxy answered such a request with 400, and Replay refused it.
`httparse`, which reads the request line, accepts every one of them.

- Registry package: https://crates.io/crates/http/1.4.0
- Upstream repository: https://github.com/hyperium/http
- Original `.crate` SHA-256:
  `e3ba2a386d7f85a81f119ad7498ebe444d2e22c2af0b86b069416ace48b3311a`
- `.cargo_vcs_info.json`, licenses, README and `Cargo.toml.orig` are retained.

Only the two byte ranges in `src/uri/path.rs` differ from the published source,
marked with `Sniper:`. In `Cargo.toml` the test targets and dev-dependencies are
left out, as the package's `tests/` is not here. Controls, spaces and fragments
are refused as before, and the authority parser is unchanged.

To update, replace the source from the new registry archive, apply the two ranges
again, and run `cargo test --test request_target_as_written`.
