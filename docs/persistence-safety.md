# Transaction snapshot safety

HTTP history snapshots copy bodies into a private temporary file, then swap in
the new body file and its in-memory offsets together.

- With no change since the last save, the body file and its metadata cache stay
  as they are.
- New, finished and annotated rows are added at the end of a copy of the body
  file, after a blank line. The cache for it is written under a second name
  before the swap, and a load takes the one whose length fits. Of two lines with
  one UUID and one number, the last counts. The whole file is written anew when a
  row was renumbered, when anything else wrote the file, or when less than three
  quarters of it is still in use.
- A save after a delete puts spaces in that copy for every line without a row, the
  earlier lines of a row too, before the swap. The other lines stay where they
  are. With no new row since the last save, the cache is such a copy too. Where the
  disk can share the blocks of a copy, as APFS does, little more than those lines
  is written.
- A record changed since capture keeps its newer body. An annotation-only edit
  keeps its annotations and adopts the moved body.
- Cancelling a save waiter neither stops a running writer nor frees its lock.
- Before a whole new file is swapped in, the optional metadata cache is durably
  removed. Annotations are written into the body file.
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
- A journal that cannot be opened stops the load and stays in its place: too many
  open files is an error that passes. One that cannot be opened for writing is
  tried again with each new row.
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
