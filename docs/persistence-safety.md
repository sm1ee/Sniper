# Transaction snapshot safety

HTTP history snapshots copy bodies into a private temporary file, then swap in
the new body file and its in-memory offsets together.

- A record changed since capture keeps its newer body. An annotation-only edit
  keeps its annotations and adopts the moved body.
- Cancelling a save waiter neither stops a running writer nor frees its lock.
- The optional metadata cache is durably removed before the swap, and
  annotations are written into the body file.
- A missing or unreadable source, or a source row that holds another record,
  aborts the snapshot: those mean stale offsets, and the bodies may still be in
  the file.
- An unparseable source row, like one left by a torn write after power loss,
  keeps its record without bodies. The file as it was is first kept beside the
  session as `.transactions.ndjson.corrupt-*`.
- A body file found cut short or gone when the session is loaded keeps the rows
  the metadata cache still lists, without bodies. The same one copy is kept, a
  later one replaces it, and the event log says how many rows are affected.
  Clearing the history, or deleting its last rows, deletes the copy too.
- A save that fails, on a full disk for one, leaves the unsaved rows in memory.
  The window says "Capture is not being saved" until a save works, and a note on
  such a row is refused.
- A new row that reuses a UUID keeps the older row's unresolved body dependency,
  so saves stay blocked rather than write an empty body.
- Repeated UUIDs are kept, in order, when the journal and checkpoint are empty.
  With journal data the snapshot is rejected and the files are left untouched.
  Older versions of Sniper may have silently deduplicated such data; recover
  from those files or a known-good backup.
- A save that a crash cut short leaves its temporary file, which can be a whole
  copy of the history. The next start removes those of Sniper's own names from
  the session directories.
- Journal cleanup is confirmed apart from the save, so a successful save can
  still report unfinished disk cleanup.

This holds only for the writable session contexts that `AppState` manages. A
second writable context on the same storage directory bypasses it.
