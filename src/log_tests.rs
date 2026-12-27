//! Tests of the log file itself. tests/persistence.rs tests the whole server.

use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;

use super::*;
use crate::cmd::{Client, Ctx, execute};

/// A file name of its own for each test, removed at the end.
struct TempFile(PathBuf);

impl TempFile {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("kvtest-log-{}-{n}", std::process::id());
        Self(std::env::temp_dir().join(name))
    }

    fn with(bytes: &[u8]) -> Self {
        let file = Self::new();
        fs::write(&file.0, bytes).unwrap();
        file
    }

    fn open(&self) -> Result<Db, String> {
        let mut db = Db::default();
        db.open_log(&self.0, Fsync::Always)?;
        Ok(db)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn run(db: &mut Db, line: &str) -> String {
    let args: Vec<&[u8]> = line.split(' ').map(str::as_bytes).collect();
    let (mut client, mut out) = (Client::default(), Vec::new());
    let mut ctx = Ctx {
        db,
        client: &mut client,
        out: &mut out,
    };
    execute(&mut ctx, &args);
    String::from_utf8(out).unwrap()
}

/// Every kind of effect. The time is 1000 ms.
const SCRIPT: &[&str] = &[
    "SET a 1",
    "MSET b 2 c 3 d 4",
    "SET t x PX 5000",
    "INCR b",
    "EXPIRE b 10",
    "INCR b",
    "SET t y",
    "PEXPIRE a 700",
    "PERSIST a",
    "DEL c d none",
    "SET empty ",
    "FLUSHDB",
    "SET a again EX 3",
    "MSET b 5 c 6",
];

fn state(db: &mut Db) -> String {
    let keys = ["a", "b", "c", "d", "t", "empty"];
    let all: Vec<String> = keys
        .iter()
        .map(|key| run(db, &format!("GET {key}")) + &run(db, &format!("PTTL {key}")))
        .collect();
    run(db, "DBSIZE") + &all.concat()
}

/// Runs the script. Returns the file, and after each command the length of the
/// file and the state of the data.
fn written_log() -> (Vec<u8>, Vec<(usize, String)>) {
    let file = TempFile::new();
    let mut db = file.open().unwrap();
    db.set_time(1000);
    let size = || fs::metadata(&file.0).unwrap().len() as usize;
    let mut steps = vec![(size(), state(&mut db))];
    for line in SCRIPT {
        assert!(!run(&mut db, line).starts_with('-'), "{line}");
        assert!(db.save());
        assert!(size() > steps.last().unwrap().0, "{line} was not logged");
        steps.push((size(), state(&mut db)));
    }
    (fs::read(&file.0).unwrap(), steps)
}

/// One command is one record, so after any cut each command is there completely
/// or not at all.
#[test]
fn a_log_cut_at_any_byte_keeps_every_complete_command() {
    let (bytes, steps) = written_log();
    for cut in 0..=bytes.len() {
        let file = TempFile::with(&bytes[..cut]);
        let mut db = file.open().unwrap();
        db.set_time(1000);
        let (size, want) = steps.iter().rev().find(|s| s.0 <= cut).unwrap_or(&steps[0]);
        assert_eq!(&state(&mut db), want, "cut at {cut}");
        assert_eq!(fs::metadata(&file.0).unwrap().len(), *size as u64);

        // The repaired file works for new commands as well.
        run(&mut db, "SET new value");
        assert!(db.save());
        drop(db);
        let mut db = file.open().unwrap();
        assert_eq!(run(&mut db, "GET new"), "$5\r\nvalue\r\n", "cut at {cut}");
    }
}

/// Not random: every single bit of the file.
#[test]
fn any_flipped_bit_is_noticed_and_the_file_is_not_changed() {
    let (bytes, _) = written_log();
    for bit in 0..bytes.len() * 8 {
        let mut damaged = bytes.clone();
        damaged[bit / 8] ^= 1 << (bit % 8);
        let file = TempFile::with(&damaged);
        let error = file.open().err().unwrap_or_else(|| panic!("bit {bit}"));
        assert!(error.contains("is damaged at byte"), "{error}");
        assert!(fs::read(&file.0).unwrap() == damaged, "bit {bit}");
    }
}

/// Damage together with a cut. The cut-off part may hide the damage, but then
/// the damaged record itself is gone. Wrong data must never appear.
#[test]
fn flipped_bits_in_a_cut_log_never_give_wrong_data() {
    let (bytes, steps) = written_log();
    let mut refused = 0;
    for n in 0..5000usize {
        let cut = 1 + n * 7919 % bytes.len();
        let bit = n * 104_729 % (cut * 8);
        let mut damaged = bytes[..cut].to_vec();
        damaged[bit / 8] ^= 1 << (bit % 8);
        match TempFile::with(&damaged).open() {
            Err(_) => refused += 1,
            Ok(mut db) => {
                db.set_time(1000);
                let (size, want) = steps.iter().rev().find(|s| s.0 <= cut).unwrap();
                assert!(bit / 8 >= *size, "damage at byte {} was ignored", bit / 8);
                assert_eq!(&state(&mut db), want);
            }
        }
    }
    assert!(refused > 3000, "{refused}");
}

#[test]
fn expiry_times_are_the_same_after_a_restart() {
    let file = TempFile::new();
    let mut db = file.open().unwrap();
    db.set_time(1000);
    for line in [
        "SET soon x EX 5",
        "SET n 1",
        "EXPIRE n 60",
        "INCR n",
        "SET gone x PX 1",
    ] {
        run(&mut db, line);
    }
    db.set_time(2000);
    assert_eq!(run(&mut db, "GET gone"), "$-1\r\n");
    db.close_log().unwrap();

    // The server was off until second 11.
    let mut db = file.open().unwrap();
    db.set_time(11_000);
    assert_eq!(run(&mut db, "PTTL n"), ":50000\r\n");
    assert_eq!(run(&mut db, "GET n"), "$1\r\n2\r\n");
    assert_eq!(run(&mut db, "DBSIZE"), ":2\r\n"); // "gone" was logged as deleted
    assert_eq!(run(&mut db, "GET soon"), "$-1\r\n");
    db.close_log().unwrap();

    // Even if the clock went back meanwhile, a removed key stays removed.
    let mut db = file.open().unwrap();
    db.set_time(1500);
    assert_eq!(run(&mut db, "MGET soon gone"), "*2\r\n$-1\r\n$-1\r\n");
}

#[test]
fn keys_removed_in_the_background_are_logged() {
    let file = TempFile::new();
    let mut db = file.open().unwrap();
    for n in 0..1000 {
        run(&mut db, &format!("SET k{n} v PX 10"));
    }
    db.set_time(10);
    while db.expiring() > 0 {
        db.tidy(100);
    }
    db.close_log().unwrap();
    assert_eq!(file.open().unwrap().len(), 0);
}

#[test]
fn binary_and_large_entries_survive() {
    let file = TempFile::new();
    let entries: Vec<(Vec<u8>, Vec<u8>)> = [0, 1, 126, 127, 600, 70_000, 3_000_000]
        .iter()
        .map(|&len| (vec![0xff; len], (0..len).map(|n| n as u8).collect()))
        .collect();
    let mut db = file.open().unwrap();
    for (key, value) in &entries {
        db.put(key, value, Some(u64::MAX - 1));
        db.end_command(true);
    }
    db.close_log().unwrap();
    let mut db = file.open().unwrap();
    for (key, value) in &entries {
        assert!(db.entry(key) == Some((value, Some(u64::MAX - 1))));
    }
}

#[test]
fn files_that_are_not_ours_or_in_use_are_refused() {
    let error = |file: &TempFile| file.open().err().expect("refused");
    let text = TempFile::with(b"my shopping list: milk, bread");
    assert!(error(&text).contains("does not start like a log file"));
    assert_eq!(fs::read(&text.0).unwrap(), b"my shopping list: milk, bread");

    let mut header = file_header();
    header[8] = 2;
    let checksum = crc32fast::hash(&header[..12]);
    header[12..].copy_from_slice(&checksum.to_le_bytes());
    assert!(error(&TempFile::with(&header)).contains("another version"));

    let file = TempFile::new();
    let _in_use = file.open().unwrap();
    assert!(error(&file).contains("in use by another server"));
    assert!(error(&TempFile("/dev/full".into())).contains("not a normal file"));
}
