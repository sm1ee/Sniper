# Notes and colors from Replace rules

A rule can replace traffic, mark matching captures with a note and color, or do
both. For example, to flag CTF flags in responses: **Response / Body**, regex
`flag\{[^}]+\}`, turn **Replace** off, then under **Note and color** set the
note `flag 탐지` and yellow.

- Notes are literal text. No scripts, variables or regex groups expand in them.
- A rule that only annotates never changes the bytes sent or received, and does
  not mark the capture as modified.
- Rule notes are system notes, kept apart from your own note on a capture, which
  rules never overwrite. Colors work with the HTTP color filter and the
  marked-request count.
- Rules apply to new traffic. Editing a rule does not revisit old captures.

## Rule JSON

`capture auto-replace list/set` and `/api/match-replace` take three optional
fields beside the existing ones:

- `annotation_only_enabled`: omitted or `null` for a replacement rule, whose On
  switch is `enabled`. `true` or `false` makes the rule annotation-only, on or
  off, and `enabled` must then be `false`. So older Sniper versions read it as a
  disabled rule rather than running its replacement.
- `annotation_note`: at most 1,024 UTF-8 bytes, 32,768 across all rules. Text
  that is only whitespace is rejected.
- `annotation_color`: `red`, `orange`, `yellow`, `green`, `blue` or `purple`.

A rule with a note or color and Replace on is a replacement rule, and an empty
replacement still deletes the matched text. An annotation-only rule with neither
a note nor a color does nothing. An empty search matches nothing.

To add a header, use the target `header_name`, an empty `search`, and the whole
header as `replace`, for example `X-Test: 1`. In the editor this is the target
**New header**. A message that already has that header with that value stays as
it is.

A rule that changes the value of `Host` does not move the request. It goes to the
server it was for, with that server's name in TLS, and only the header says the new
host.

## One host or path

**Host and path** in the editor limits a rule to the requests that go there, and
to their responses. The host is a pattern as in Scope, such as `*.example.com`,
and the path is a part of the path, such as `/api/me`. The query counts only for a
path with a `?` in it. A response from another place is not held for the rule.

**Replace in this response…** in the menu of a response opens a new rule for its
host and path. On a JSON value it looks for that name and value, and `true` and
`false` are turned round. Change what you want and save it.

In rule JSON these are `host_pattern` and `path_pattern`. A rule with either is
written with `enabled` and `annotation_only_enabled` off, because an older
Sniper would run it everywhere, and `conditional_enabled` says whether it is on.
To turn one off, set `conditional_enabled` to `false`.

## Order

Rules run in saved order. The last matching color wins, and response colors come
after request colors. Once you set or clear a capture's color, or edit its note,
rules no longer change its color.

## Streamed responses

A rule that replaces in the body of responses holds each response until all of
it is there. An event stream (`text/event-stream`) and a response over 64 MiB
pass as they arrive: rules for headers run, rules for the body do not, and a
note on the row says so. A rule for headers alone holds nothing.

Annotation-only rules do not make Sniper buffer a streamed response. Their body
conditions run on the complete retained text when the stream completes. A body
that was truncated, cut off, not valid UTF-8 or not decodable does not match,
and a system note says it was not checked. The same happens when an earlier
replacement changed `Content-Encoding`. Header conditions still apply. Buffered
responses are checked on their full text, within the usual decoding limits.
