//! What open connections have read, on disk while they are open: a record in
//! `tcp-history/` has its bytes only once its connection ended, and a kill took
//! all that one had read for hours. One file for the session, beside that
//! folder: an older version records nothing while it finds a file in there that
//! it does not know.
use super::*;
use std::{
    fs::File,
    io::{BufRead, Write},
    sync::atomic::AtomicBool,
};

/// From a change to its save, so that one sync serves every connection.
const DELAY: Duration = Duration::from_secs(1);
/// Lines of ended connections and old counts stay until the file is this much
/// more than twice what it was when it was last written anew.
const REWRITE_BYTES: u64 = if cfg!(test) { 64 } else { 16 * 1024 } * 1024;

/// How much of a connection the file has. One that differs gets a new line.
type Mark = [u64; 7];

fn mark(record: &TcpConnection) -> Mark {
    [
        record.chunks.len() as u64,
        record.intercept_events.len() as u64,
        record.intercept_event_count,
        record.client_bytes,
        record.server_bytes,
        record.client_received_bytes,
        record.server_received_bytes,
    ]
}

struct Open {
    file: File,
    marks: BTreeMap<Uuid, Mark>,
    rewrite_at: u64,
}

pub(super) struct Journal {
    path: PathBuf,
    history: Arc<std::sync::Mutex<History>>,
    intercept: Arc<std::sync::Mutex<InterceptRuntime>>,
    scheduled: AtomicBool,
    open: std::sync::Mutex<Option<Open>>,
}

/// The file for the records in `directory`.
pub(super) fn path(directory: &std::path::Path) -> PathBuf {
    directory.with_extension("journal")
}

impl Journal {
    pub(super) fn new(
        directory: &std::path::Path,
        history: Arc<std::sync::Mutex<History>>,
        intercept: Arc<std::sync::Mutex<InterceptRuntime>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            path: path(directory),
            history,
            intercept,
            scheduled: AtomicBool::new(false),
            open: std::sync::Mutex::new(None),
        })
    }

    /// Has a change saved soon. To be called after the change: a save that has
    /// begun may have missed it.
    pub(super) fn schedule(self: &Arc<Self>) {
        if self.scheduled.swap(true, Ordering::SeqCst) {
            return;
        }
        let journal = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(DELAY).await;
            journal.save(false).await;
        });
    }

    /// Saves what changed, off the runtime, or, `anew`, only what is still open.
    /// Says whether it did.
    pub(super) async fn save(self: &Arc<Self>, anew: bool) -> bool {
        let journal = self.clone();
        let saved = tokio::task::spawn_blocking(move || {
            let mut open = journal.open.lock().unwrap();
            // Not before the lock: on a disk that hangs, saves would pile up.
            journal.scheduled.store(false, Ordering::SeqCst);
            let Err(error) = journal.write(&mut open, anew) else {
                return true;
            };
            tracing::warn!(?error, "failed to save what open TCP connections read");
            // Memory has it all, and the next save writes a new file with it.
            if let Some(open) = open.as_mut() {
                open.rewrite_at = 0;
            }
            // What was cleared must go, on a full disk too.
            anew && {
                *open = None;
                remove(&journal.path).is_ok()
            }
        });
        saved.await.unwrap_or(false)
    }

    fn write(&self, open: &mut Option<Open>, anew: bool) -> anyhow::Result<()> {
        let unsaved: Vec<Uuid> = (self.history.lock().unwrap().records.values())
            .filter(|record| !record.durable && record.status != "interrupted")
            .filter(|record| mark(record) != Mark::default())
            .map(|record| record.id)
            .collect();
        if unsaved.is_empty() {
            if open.take().is_some() || anew {
                remove(&self.path)?;
            }
            return Ok(());
        }
        if let Some(open) = open.as_mut().filter(|_| !anew) {
            if open.file.metadata()?.len() <= open.rewrite_at {
                if self.append(&open.file, &mut open.marks, &unsaved)? {
                    open.file.sync_data()?;
                }
                return Ok(());
            }
        }
        let temporary = self.path.with_extension(format!("tmp-{}", Uuid::new_v4()));
        let mut marks = BTreeMap::new();
        let written = (|| -> anyhow::Result<u64> {
            let file = crate::platform::create_private_file(&temporary)?;
            self.append(&file, &mut marks, &unsaved)?;
            file.sync_all()?;
            let length = file.metadata()?.len();
            drop(file);
            // Closed before it is replaced, for Windows.
            *open = None;
            crate::platform::rename(&temporary, &self.path)?;
            Ok(length)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        let length = written?;
        *open = Some(Open {
            file: crate::platform::open_private_append_file(&self.path, false)?,
            marks,
            rewrite_at: 2 * length + REWRITE_BYTES,
        });
        if let Some(parent) = self.path.parent() {
            crate::platform::sync_directory(parent)?;
        }
        Ok(())
    }

    /// A line for each connection that differs from its mark.
    fn append(
        &self,
        file: &File,
        marks: &mut BTreeMap<Uuid, Mark>,
        ids: &[Uuid],
    ) -> anyhow::Result<bool> {
        let mut writer = std::io::BufWriter::new(file);
        let mut any = false;
        for id in ids {
            let Some((line, now)) = self.since(*id, marks.get(id)) else {
                continue;
            };
            serde_json::to_writer(&mut writer, &line)?;
            writer.write_all(b"\n")?;
            marks.insert(*id, now);
            any = true;
        }
        writer.flush()?;
        Ok(any)
    }

    /// The record with only the chunks and events that came after `last`.
    fn since(&self, id: Uuid, last: Option<&Mark>) -> Option<(TcpConnection, Mark)> {
        let intercept = self.intercept.lock().unwrap();
        let mut history = self.history.lock().unwrap();
        let record = history
            .records
            .get_mut(&id)
            .filter(|record| !record.durable)?;
        let now = mark(record);
        if last == Some(&now) {
            return None;
        }
        let [chunks, events, ..] = last.copied().unwrap_or_default();
        // Set apart, so that the relay does not wait for a copy of them all.
        let all_chunks = std::mem::take(&mut record.chunks);
        let all_events = std::mem::take(&mut record.intercept_events);
        let mut line = record.clone();
        line.chunks = all_chunks[chunks as usize..].to_vec();
        line.intercept_events = all_events[events as usize..].to_vec();
        record.chunks = all_chunks;
        record.intercept_events = all_events;
        // Without an end, which tells `read` that the next line has it anew.
        let held = (intercept.pending.values()).filter(|range| range.connection_id == id);
        line.intercept_events.extend(held.map(PendingRange::whole));
        Some((line, now))
    }
}

pub(super) fn remove(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// What the connections that `was_open` knows had read, as interrupted records.
pub(super) fn read(
    path: &std::path::Path,
    was_open: impl Fn(Uuid) -> bool,
) -> std::io::Result<Vec<TcpConnection>> {
    let mut reader = match File::open(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        file => std::io::BufReader::new(file?),
    };
    let mut found = BTreeMap::<Uuid, TcpConnection>::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        // The end cut this write short. All before it counts.
        let Ok(mut next) = serde_json::from_slice::<TcpConnection>(&line) else {
            break;
        };
        line.clear();
        if !was_open(next.id) {
            continue;
        }
        if let Some(mut before) = found.remove(&next.id) {
            (before.intercept_events).retain(|event| event.ended_at.is_some());
            before.chunks.append(&mut next.chunks);
            before.intercept_events.append(&mut next.intercept_events);
            next.chunks = before.chunks;
            next.intercept_events = before.intercept_events;
        }
        found.insert(next.id, next);
    }
    Ok(found.into_values().map(interrupted).collect())
}

fn interrupted(mut record: TcpConnection) -> TcpConnection {
    record.status = "interrupted".into();
    record.ended_at = None;
    record.failure = None;
    record.durable = false;
    record.capture_truncated = true;
    record.intercept_truncated = true;
    let (ended, held): (Vec<_>, Vec<_>) = std::mem::take(&mut record.intercept_events)
        .into_iter()
        .partition(|event| event.ended_at.is_some());
    record.intercept_events = ended;
    for mut event in held {
        if event.state != "dropped" {
            event.state = "cancelled".into();
        }
        event.revision += 1;
        // The last that is known of it.
        event.ended_at = Some(event.decided_at.unwrap_or(event.received_at));
        keep_event(&mut record, event);
    }
    record
}
