//! The log file: every change of the data, so that a restart brings it back.
//!
//! The log holds effects, not commands. `INCR` is stored as the new value and
//! `EXPIRE` as a moment in time, so replaying it never depends on the clock.
//!
//! ```text
//! file:   "KVSTORE\n"  version: 4 bytes  checksum of these 12 bytes: 4 bytes
//!         then any number of records
//! record: length of the effects  checksum of the length  checksum of the effects
//!         (4 bytes each)         then the effects
//! ```
//!
//! All numbers are little-endian; checksums are CRC-32. One command makes one
//! record, so after a crash a command is there completely or not at all.
//!
//! The length has its own checksum for a reason: a crash can only cut off the
//! end of the file. If the length is intact but bytes are missing, the record
//! was cut off. If the length itself is damaged, it must not look like that,
//! because then everything after it would be thrown away silently.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::db::Db;

const MAGIC: &[u8; 8] = b"KVSTORE\n";
const VERSION: u32 = 1;
const FILE_HEADER: usize = 16;
const RECORD_HEADER: usize = 12;

// The first byte of each effect.
const PUT: u8 = 1; // expiry time, key, value
const DELETE: u8 = 2; // key
const SET_EXPIRY: u8 = 3; // expiry time, key
const CLEAR: u8 = 4;

/// Stored instead of an expiry time when a key never expires.
const NEVER: u64 = u64::MAX;

/// The buffer keeps at most this much memory between two rounds.
const KEEP_CAPACITY: usize = 1024 * 1024;

/// When written data must reach the disk itself, not only the system's memory.
/// A crash of this program loses nothing in either mode. The difference matters
/// when the whole computer stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fsync {
    /// Before the client gets its reply.
    Always,
    /// About once per second, on another thread.
    EverySecond,
}

pub(crate) struct Log {
    file: Arc<File>,
    /// Records that are not written yet, the last one perhaps unfinished.
    buffer: Vec<u8>,
    /// Where the unfinished record starts.
    record: Option<usize>,
    /// Records in the buffer that belong to write commands. Their clients must
    /// not get a reply yet.
    writes: usize,
    /// Set after the first failure, forever. After a failed flush nobody knows
    /// what is on the disk, and a second try can report success wrongly.
    failed: Option<String>,
    /// Only for `Fsync::EverySecond`.
    flusher: Option<Flusher>,
}

impl Log {
    /// Loads the log into an empty database and prepares it for new records.
    /// Creates the file if there is none. The error is a text for the user.
    pub fn open(path: &Path, fsync: Fsync, db: &mut Db) -> Result<Self, String> {
        let name = path.display();
        let fail = |what: &str, e: std::io::Error| format!("cannot {what} log file {name}: {e}");

        if fs::metadata(path).is_ok_and(|found| !found.is_file()) {
            return Err(format!("{name} is not a normal file"));
        }
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600) // only the owner may read the data
            .open(path)
            .map_err(|e| fail("open", e))?;
        // The system removes the lock when the program ends, however it ends.
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(format!("log file {name} is in use by another server"));
            }
            Err(TryLockError::Error(e)) => return Err(fail("lock", e)),
        }

        let size = file.metadata().map_err(|e| fail("read", e))?.len();
        let good = match load(&file, size, db) {
            Ok(good) => good,
            Err(LoadError::Io(e)) => return Err(fail("read", e)),
            Err(LoadError::Damaged(at, what)) => {
                return Err(format!(
                    "log file {name} is damaged at byte {at}: {what}. The file was not changed. \
                     Restore it from a backup, or move it away to start without data"
                ));
            }
        };
        if good == 0 {
            // A new file, or one whose creation was interrupted.
            let create = || {
                file.set_len(0)?;
                (&file).write_all(&file_header())?;
                file.sync_all()?;
                // The file's name is stored in the directory. Without this the
                // whole file could be missing after a power cut.
                let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
                File::open(folder.unwrap_or(Path::new(".")))?.sync_all()
            };
            create().map_err(|e| fail("create", e))?;
        } else if good < size {
            file.set_len(good)
                .and_then(|()| file.sync_all())
                .map_err(|e| fail("repair", e))?;
            eprintln!(
                "warning: the last record of log file {name} was cut off, probably by a crash; \
                 removed its {} bytes",
                size - good
            );
        }

        let file = Arc::new(file);
        let flusher = match fsync {
            Fsync::Always => None,
            Fsync::EverySecond => {
                Some(Flusher::start(file.clone()).map_err(|e| fail("start the thread for", e))?)
            }
        };
        Ok(Self {
            file,
            buffer: Vec::new(),
            record: None,
            writes: 0,
            failed: None,
            flusher,
        })
    }

    pub fn put(&mut self, key: &[u8], value: &[u8], expires: Option<u64>) {
        self.effect(PUT, expires, &[key, value]);
    }

    pub fn delete(&mut self, key: &[u8]) {
        self.effect(DELETE, None, &[key]);
    }

    pub fn set_expiry(&mut self, key: &[u8], expires: Option<u64>) {
        self.effect(SET_EXPIRY, expires, &[key]);
    }

    pub fn clear(&mut self) {
        self.effect(CLEAR, None, &[]);
    }

    fn effect(&mut self, kind: u8, expires: Option<u64>, parts: &[&[u8]]) {
        if self.failure().is_some() {
            // Only expired keys are still removed now. They expire again
            // after a restart, so nothing is lost.
            return;
        }
        if self.record.is_none() {
            self.record = Some(self.buffer.len());
            self.buffer.extend([0; RECORD_HEADER]);
        }
        self.buffer.push(kind);
        if matches!(kind, PUT | SET_EXPIRY) {
            self.buffer.extend(expires.unwrap_or(NEVER).to_le_bytes());
        }
        for part in parts {
            self.buffer.extend((part.len() as u32).to_le_bytes());
            self.buffer.extend_from_slice(part);
        }
    }

    /// Ends the record of one command, if the command changed anything.
    /// `is_write` is false when a read only removed an expired key: that is not
    /// worth waiting for.
    pub fn end_record(&mut self, is_write: bool) {
        let Some(start) = self.record.take() else {
            return;
        };
        let (header, effects) = self.buffer[start..].split_at_mut(RECORD_HEADER);
        let len = u32::try_from(effects.len()).expect("commands are far smaller than 4 GiB");
        header.copy_from_slice(&record_header(len, crc32fast::hash(effects)));
        self.writes += usize::from(is_write);
    }

    /// Number of finished write commands that `save` has not saved yet.
    pub fn unsaved_writes(&self) -> usize {
        self.writes
    }

    /// Why no more writes are possible, if so.
    pub fn failure(&self) -> Option<&str> {
        let flusher = self.flusher.as_ref();
        self.failed
            .as_deref()
            .or_else(|| flusher.and_then(|f| f.shared.failed.get()).map(|e| &e[..]))
    }

    /// Writes all finished records, and with `Fsync::Always` waits until they
    /// are on the disk. If this returns false, the waiting writes must not be
    /// confirmed.
    pub fn save(&mut self) -> bool {
        let writes = std::mem::take(&mut self.writes);
        if self.failure().is_some() {
            self.buffer = Vec::new();
            return false;
        }
        if self.buffer.is_empty() {
            return true;
        }

        let written = (&*self.file).write_all(&self.buffer);
        self.buffer.clear();
        self.buffer.shrink_to(KEEP_CAPACITY);
        let result = match (written, &self.flusher) {
            (Err(e), _) => Err(format!("cannot write: {e}")),
            (Ok(()), Some(flusher)) => {
                flusher.written();
                Ok(())
            }
            (Ok(()), None) if writes > 0 => flush(&self.file),
            (Ok(()), None) => Ok(()),
        };
        if let Err(error) = result {
            report(&error);
            self.failed = Some(error);
            return false;
        }
        true
    }

    /// Saves and flushes everything. For a clean end of the program.
    pub fn close(mut self) -> Result<(), String> {
        self.save();
        if let Some(flusher) = &mut self.flusher {
            flusher.stop();
        }
        match self.failure() {
            Some(error) => Err(error.to_owned()),
            None => flush(&self.file),
        }
    }
}

fn flush(file: &File) -> Result<(), String> {
    file.sync_data().map_err(|e| format!("cannot flush: {e}"))
}

fn report(error: &str) {
    eprintln!("the log file failed, so all writes are refused from now on: {error}");
}

/// The thread that flushes about once per second. It sleeps while nothing is
/// written.
struct Flusher {
    shared: Arc<Shared>,
    /// Dropping it ends the thread.
    wake: Option<SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    /// Something was written since the last flush began.
    dirty: AtomicBool,
    failed: OnceLock<String>,
}

impl Flusher {
    fn start(file: Arc<File>) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            dirty: AtomicBool::new(false),
            failed: OnceLock::new(),
        });
        let (wake, woken) = sync_channel::<()>(1);
        let for_thread = shared.clone();
        let run = move || {
            while woken.recv().is_ok() {
                // Collect the writes of one second. `close` flushes the rest.
                let end = Instant::now() + Duration::from_secs(1);
                while let Some(left) = end.checked_duration_since(Instant::now()) {
                    if woken.recv_timeout(left) == Err(RecvTimeoutError::Disconnected) {
                        return;
                    }
                }
                // First this, then the flush: a write in between asks again.
                for_thread.dirty.store(false, Ordering::SeqCst);
                if let Err(error) = flush(&file) {
                    report(&error);
                    let _ = for_thread.failed.set(error);
                    return;
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("log-flush".into())
            .spawn(run)?;
        Ok(Self {
            shared,
            wake: Some(wake),
            thread: Some(thread),
        })
    }

    /// Asks for a flush within about a second.
    fn written(&self) {
        if !self.shared.dirty.swap(true, Ordering::SeqCst)
            && let Some(wake) = &self.wake
        {
            // If the channel is full, the thread is about to wake up anyway.
            let _ = wake.try_send(());
        }
    }

    fn stop(&mut self) {
        self.wake = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn file_header() -> [u8; FILE_HEADER] {
    let mut header = [0; FILE_HEADER];
    header[..8].copy_from_slice(MAGIC);
    header[8..12].copy_from_slice(&VERSION.to_le_bytes());
    let checksum = crc32fast::hash(&header[..12]);
    header[12..].copy_from_slice(&checksum.to_le_bytes());
    header
}

fn record_header(len: u32, checksum: u32) -> [u8; RECORD_HEADER] {
    let mut header = [0; RECORD_HEADER];
    header[..4].copy_from_slice(&len.to_le_bytes());
    let len_checksum = crc32fast::hash(&header[..4]);
    header[4..8].copy_from_slice(&len_checksum.to_le_bytes());
    header[8..].copy_from_slice(&checksum.to_le_bytes());
    header
}

enum LoadError {
    Io(std::io::Error),
    /// Where, and what is wrong.
    Damaged(u64, &'static str),
}

impl From<std::io::Error> for LoadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Applies all complete records to `db`. Returns how many bytes of the file are
/// good; anything after that is a record that was cut off.
fn load(file: &File, size: u64, db: &mut Db) -> Result<u64, LoadError> {
    let mut input = BufReader::with_capacity(1024 * 1024, file);
    let mut start = Vec::new();
    input
        .by_ref()
        .take(FILE_HEADER as u64)
        .read_to_end(&mut start)?;
    if start != file_header() {
        if file_header().starts_with(&start) {
            return Ok(0);
        }
        let ours = start.starts_with(MAGIC);
        let checksum = start
            .get(12..)
            .map(|c| c == crc32fast::hash(&start[..12]).to_le_bytes());
        return Err(LoadError::Damaged(
            0,
            match (ours, checksum) {
                (true, Some(true)) => "it was made by another version of this program",
                (true, _) => "its header is damaged",
                (false, _) => "it does not start like a log file of this program",
            },
        ));
    }

    let mut at = FILE_HEADER as u64;
    let mut effects = Vec::new();
    loop {
        let left = size - at;
        if left < RECORD_HEADER as u64 {
            return Ok(at); // the end, or a header that was cut off
        }
        let mut header = [0; RECORD_HEADER];
        input.read_exact(&mut header)?;
        let number = |n: usize| {
            let bytes = header[n..].first_chunk().expect("4 bytes");
            u32::from_le_bytes(*bytes)
        };
        let (len, checksum) = (number(0), number(8));
        if header != record_header(len, checksum) {
            return Err(LoadError::Damaged(at, "wrong checksum of a record header"));
        }
        if left - (RECORD_HEADER as u64) < u64::from(len) {
            return Ok(at);
        }
        effects.resize(len as usize, 0);
        input.read_exact(&mut effects)?;
        if crc32fast::hash(&effects) != checksum {
            return Err(LoadError::Damaged(at, "wrong checksum of a record"));
        }
        if apply(&effects, db).is_none() {
            return Err(LoadError::Damaged(at, "a record that makes no sense"));
        }
        at += RECORD_HEADER as u64 + u64::from(len);
    }
}

/// Repeats the effects of one record. `None` if they are not understood.
fn apply(mut effects: &[u8], db: &mut Db) -> Option<()> {
    fn take<'a>(from: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
        from.split_off(..len)
    }
    fn part<'a>(from: &mut &'a [u8]) -> Option<&'a [u8]> {
        let len = u32::from_le_bytes(take(from, 4)?.try_into().ok()?);
        take(from, len as usize)
    }
    fn expiry(from: &mut &[u8]) -> Option<Option<u64>> {
        let at = u64::from_le_bytes(take(from, 8)?.try_into().ok()?);
        Some((at != NEVER).then_some(at))
    }

    while let Some(kind) = effects.split_off_first() {
        let from = &mut effects;
        match *kind {
            PUT => {
                let (expires, key, value) = (expiry(from)?, part(from)?, part(from)?);
                db.put(key, value, expires);
            }
            DELETE => drop(db.delete(part(from)?)),
            SET_EXPIRY => {
                let (expires, key) = (expiry(from)?, part(from)?);
                db.set_expiry(key, expires);
            }
            CLEAR => db.clear(),
            _ => return None,
        }
    }
    Some(())
}

#[cfg(test)]
#[path = "log_tests.rs"]
mod tests;
