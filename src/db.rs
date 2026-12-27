//! All keys and values, with their expiry times.
//!
//! An expiry time is absolute: milliseconds since 1970. So it stays correct
//! while the server is off. A key whose time has come is removed when a command
//! touches it, or else by `tidy`, which walks through the table in small steps.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::log::{Fsync, Log};
use crate::table::Table;

/// The pause between two steps of housekeeping when nobody needs anything. It
/// keeps the CPU mostly idle even while a lot of work is left.
const TIDY_PAUSE: Duration = Duration::from_millis(1);
/// The system clock can jump, so look at it again after this time at the latest.
const LONGEST_SLEEP: u64 = 10_000;

/// Keys and values are plain bytes, so any data is allowed.
#[derive(Default)]
pub struct Db {
    map: Table,
    /// The current time. It stands still while a command runs, so one command
    /// never sees a key both before and after it expires.
    now: u64,
    /// Every change goes here as well, if there is a log file.
    log: Option<Log>,
}

/// Milliseconds since 1970.
pub fn system_time() -> u64 {
    let since_1970 = SystemTime::now().duration_since(UNIX_EPOCH);
    since_1970.unwrap_or_default().as_millis() as u64
}

impl Db {
    /// The database never looks at the clock itself. That lets tests choose any
    /// time they like.
    pub fn set_time(&mut self, now: u64) {
        self.now = now;
    }

    pub fn now(&self) -> u64 {
        self.now
    }

    /// Number of keys. Like Redis, this includes expired keys that nothing has
    /// removed yet.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Number of keys that have an expiry time.
    pub fn expiring(&self) -> usize {
        self.map.expiring()
    }

    pub fn get(&mut self, key: &[u8]) -> Option<&[u8]> {
        self.entry(key).map(|(value, _)| value)
    }

    /// The value of a key, and when it expires. `None` there means never.
    pub fn entry(&mut self, key: &[u8]) -> Option<(&[u8], Option<u64>)> {
        let place = self.map.find(key)?;
        let expires = self.map.expires(place);
        if expires.is_some_and(|at| at <= self.now) {
            self.delete(key);
            return None;
        }
        Some((self.map.value(place), expires))
    }

    pub fn contains(&mut self, key: &[u8]) -> bool {
        self.get(key).is_some()
    }

    /// `None`: no such key. `Some(None)`: the key never expires.
    pub fn expiry(&mut self, key: &[u8]) -> Option<Option<u64>> {
        self.entry(key).map(|(_, expires)| expires)
    }

    /// Adds or replaces a key. Its old expiry time is replaced as well.
    pub fn put(&mut self, key: &[u8], value: &[u8], expires: Option<u64>) {
        self.map.insert_until(key, value, expires);
        if let Some(log) = &mut self.log {
            log.put(key, value, expires);
        }
    }

    /// Changes only the expiry time of a key that exists.
    pub fn set_expiry(&mut self, key: &[u8], expires: Option<u64>) {
        self.map.set_expires(key, expires);
        if let Some(log) = &mut self.log {
            log.set_expiry(key, expires);
        }
    }

    /// Returns whether the key existed.
    pub fn delete(&mut self, key: &[u8]) -> bool {
        let existed = self.map.remove(key);
        if existed && let Some(log) = &mut self.log {
            log.delete(key);
        }
        existed
    }

    pub fn clear(&mut self) {
        self.map.clear();
        if let Some(log) = &mut self.log {
            log.clear();
        }
    }

    /// Loads a log file into this empty database, and from now on writes every
    /// change there. The error is a text for the user.
    pub fn open_log(&mut self, path: &Path, fsync: Fsync) -> Result<(), String> {
        self.log = Some(Log::open(path, fsync, self)?);
        Ok(())
    }

    /// Must be called after each command: its changes become one record.
    pub fn end_command(&mut self, is_write: bool) {
        if let Some(log) = &mut self.log {
            log.end_record(is_write);
        }
    }

    /// Number of write commands whose changes are not in the log file yet.
    /// Until `save`, their replies must not be sent, and neither must replies
    /// that show those changes to others.
    pub fn unsaved_writes(&self) -> usize {
        self.log.as_ref().map_or(0, Log::unsaved_writes)
    }

    /// Writes all changes to the log file. If this returns false, the writes
    /// that were waiting must not be confirmed.
    pub fn save(&mut self) -> bool {
        self.log.as_mut().is_none_or(Log::save)
    }

    /// Why writes are refused, if they are.
    pub fn log_failure(&self) -> Option<&str> {
        self.log.as_ref().and_then(Log::failure)
    }

    /// Saves and flushes everything at the end of the program.
    pub fn close_log(&mut self) -> Result<(), String> {
        self.log.take().map_or(Ok(()), Log::close)
    }

    /// Does a small part of the housekeeping: resizing the table, freeing memory
    /// and removing expired keys. `effort` limits it. Returns how long to wait
    /// before the next step, or `None` if nothing will be left to do.
    pub fn tidy(&mut self, effort: usize) -> Option<Duration> {
        let busy = self.map.tidy(effort);
        for _ in 0..effort {
            match self.map.next_expired(self.now) {
                Some(Some(key)) => {
                    self.delete(&key);
                    self.end_command(false);
                }
                Some(None) => {}
                None => break,
            }
        }
        if busy {
            return Some(TIDY_PAUSE);
        }
        let wait = self.map.next_search()?.saturating_sub(self.now);
        Some(Duration::from_millis(wait.min(LONGEST_SLEEP)).max(TIDY_PAUSE))
    }
}
