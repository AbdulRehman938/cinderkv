//! Tests the log file with the whole server: restarts, kills and disk errors.
//! Disk errors are made by strace, which lets chosen system calls fail or take
//! longer. So the server itself needs no code for these tests.

mod common;

use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{PROGRAM, Server, ask, connect, eventually, exchange, words};

/// A folder of its own for each test. It is on a real disk, unlike /tmp.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("persistence-{}-{n}", std::process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn log(&self) -> String {
        self.0.join("data.log").to_str().unwrap().to_owned()
    }

    fn start(&self, fsync: &str) -> Server {
        Server::start_with(&["--log-file", &self.log(), "--fsync", fsync])
    }

    /// Starts the server under strace, which changes the calls that are named.
    /// Returns also the file with all flushes and writes to the log file.
    fn start_traced(&self, fsync: &str, inject: &str) -> (Server, PathBuf) {
        let trace = self.0.join("trace");
        let server = Server::launch(
            Command::new("strace")
                .args(["-f", "-P", &self.log(), "-e", "trace=write,fdatasync"])
                .args(["-e", &format!("inject={inject}"), "-o"])
                .arg(&trace)
                .args([PROGRAM, "--log-file", &self.log(), "--fsync", fsync]),
        );
        (server, trace)
    }

    /// Runs the server when it is expected to end by itself.
    fn run(&self) -> Output {
        Command::new(PROGRAM)
            .args(["--port", "0", "--log-file", &self.log()])
            .output()
            .unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const REFUSED: &str = "-ERR writes are refused because the log file failed";
const NOT_SAVED: &str = "-ERR this write may be lost, because the log file failed\r\n";

fn reply(server: &Server, line: &str) -> String {
    String::from_utf8(exchange(server.addr, &words(line))).unwrap()
}

#[test]
fn data_survives_a_clean_restart() {
    let folder = Folder::new();
    for (fsync, before) in [("always", ":0\r\n"), ("everysec", ":4\r\n")] {
        let mut server = folder.start(fsync);
        assert_eq!(reply(&server, "DBSIZE"), before);
        for line in [
            "FLUSHDB",
            "MSET a 1 b 2 c 3",
            "INCR a",
            "DEL c",
            "SET t x EX 1000",
            "SET n x",
        ] {
            assert!(!reply(&server, line).starts_with('-'), "{line}");
        }
        assert_eq!(server.stop("TERM"), Some(0));

        let server = folder.start(fsync);
        assert_eq!(
            reply(&server, "MGET a b c"),
            "*3\r\n$1\r\n2\r\n$1\r\n2\r\n$-1\r\n"
        );
        let ttl = reply(&server, "TTL t");
        assert!(
            [":1000\r\n", ":999\r\n", ":998\r\n"].contains(&&ttl[..]),
            "{ttl}"
        );
        server.assert_not_spinning();
    }
}

#[test]
fn a_cut_off_end_is_repaired_with_a_warning() {
    let folder = Folder::new();
    let mut server = folder.start("always");
    reply(&server, "SET a 1");
    reply(&server, "SET b 2");
    server.stop("TERM");
    let log = std::fs::File::options()
        .write(true)
        .open(folder.log())
        .unwrap();
    log.set_len(log.metadata().unwrap().len() - 1).unwrap();

    let errors = std::fs::File::create(folder.0.join("errors")).unwrap();
    let server = Server::launch(
        Command::new(PROGRAM)
            .args(["--log-file", &folder.log()])
            .stderr(errors),
    );
    let errors = std::fs::read_to_string(folder.0.join("errors")).unwrap();
    assert!(errors.contains("warning: the last record"), "{errors}");
    assert_eq!(reply(&server, "MGET a b"), "*2\r\n$1\r\n1\r\n$-1\r\n");
}

#[test]
fn a_damaged_or_shared_log_stops_the_start() {
    let folder = Folder::new();
    let mut server = folder.start("always");
    reply(&server, "SET a 1");
    reply(&server, "SET b 2");

    let refused = |want: &str| {
        let output = folder.run();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            (output.status.code(), &output.stdout[..]),
            (Some(1), &b""[..])
        );
        assert!(errors.contains(want), "{errors}");
    };
    refused("is in use by another server");
    assert_eq!(reply(&server, "SET c 3"), "+OK\r\n");
    server.stop("TERM");

    let mut bytes = std::fs::read(folder.log()).unwrap();
    bytes[40] ^= 1; // inside the first record
    std::fs::write(folder.log(), &bytes).unwrap();
    refused("is damaged at byte 16");
    assert!(std::fs::read(folder.log()).unwrap() == bytes);
}

/// 100 times: several clients write as fast as they can, the server is killed
/// at a random moment, and after a restart every confirmed write must be there.
#[test]
fn no_confirmed_write_is_lost_in_100_kills() {
    const CLIENTS: usize = 16;
    let folder = Folder::new();
    // Per client: how many writes were confirmed in total.
    let mut confirmed = [0usize; CLIENTS];
    let mut saved_without_reply = 0;
    for round in 0..100u64 {
        let mut server = folder.start("always");
        for (id, confirmed) in confirmed.iter_mut().enumerate() {
            let number = |key: String| {
                let text = reply(&server, &format!("GET {key}"));
                let last = text.trim().rsplit('\n').next().unwrap();
                last.parse().unwrap_or(0) // "$-1" if there is no such key
            };
            let count: usize = number(format!("count:{id}"));
            // One more is possible: saved, but killed before the reply.
            assert!(
                count == *confirmed || count == *confirmed + 1,
                "round {round}: {confirmed} writes were confirmed, but {count} found"
            );
            // The three keys of one command are always saved together.
            assert_eq!(number(format!("last:{id}")), count);
            assert_eq!(number(format!("key:{id}:{count}")), count);
            saved_without_reply += count - *confirmed;
            *confirmed = count;
        }

        let streams = [(); CLIENTS].map(|()| connect(server.addr));
        std::thread::scope(|scope| {
            for ((id, confirmed), mut stream) in confirmed.iter_mut().enumerate().zip(streams) {
                scope.spawn(move || {
                    loop {
                        let n = *confirmed + 1;
                        let line = format!("MSET count:{id} {n} last:{id} {n} key:{id}:{n} {n}");
                        let mut reply = [0; 5];
                        let sent = stream.write_all(&words(&line));
                        match sent.and_then(|()| stream.read_exact(&mut reply)) {
                            Ok(()) => assert_eq!(&reply, b"+OK\r\n"),
                            Err(e) => {
                                assert_ne!(e.kind(), ErrorKind::WouldBlock, "no reply");
                                return;
                            }
                        }
                        *confirmed = n;
                    }
                });
            }
            // From 5 to 44 ms, in a mixed-up order.
            std::thread::sleep(Duration::from_millis(5 + round * 17 % 40));
            server.stop("KILL");
        });
    }

    // At the end, every single key, not only the newest ones.
    let server = folder.start("always");
    let mut stream = connect(server.addr);
    for (id, &confirmed) in confirmed.iter().enumerate() {
        for n in 1..=confirmed {
            let text = n.to_string();
            let want = format!("${}\r\n{text}\r\n", text.len());
            ask(&mut stream, &format!("GET key:{id}:{n}"), &want);
        }
    }
    let total: usize = confirmed.iter().sum();
    println!("{total} writes, 100 kills, {saved_without_reply} saved just before the reply");
    assert!(total > 1000, "only {total} writes: the test did too little");
}

/// The flush is made slow. The reply must come after it, also the reply to
/// another client that could see the unsaved value.
#[test]
fn always_replies_only_after_the_flush() {
    let folder = Folder::new();
    let (server, _) = folder.start_traced("always", "fdatasync:delay_enter=300000");
    let mut reader = connect(server.addr);
    ask(&mut reader, "GET a", "$-1\r\n");
    for n in 1..=3 {
        let start = Instant::now();
        assert_eq!(reply(&server, &format!("SET a {n}")), "+OK\r\n");
        assert!(
            start.elapsed() >= Duration::from_millis(300),
            "{:?}",
            start.elapsed()
        );
        ask(&mut reader, "GET a", &format!("$1\r\n{n}\r\n"));
    }
    // One flush for many commands: 100 flushes would take 30 seconds.
    let start = Instant::now();
    let many = exchange(server.addr, &words("INCR a").repeat(100));
    assert!(many.ends_with(b":103\r\n"));
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn everysec_flushes_without_making_clients_wait() {
    let folder = Folder::new();
    let (server, trace) = folder.start_traced("everysec", "fdatasync:delay_enter=1500000");
    let flushes = || {
        let text = std::fs::read_to_string(&trace).unwrap();
        text.lines()
            .filter(|line| line.contains("fdatasync("))
            .count()
    };
    let mut stream = connect(server.addr);
    let start = Instant::now();
    let mut slowest = Duration::ZERO;
    while start.elapsed() < Duration::from_secs(4) {
        let one = Instant::now();
        ask(&mut stream, "SET a 1", "+OK\r\n");
        slowest = slowest.max(one.elapsed());
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(slowest < Duration::from_millis(500), "{slowest:?}");
    let count = flushes();
    assert!((1..=4).contains(&count), "{count} flushes in 4 seconds");
}

/// After a failure: no confirmed write, no new writes, but reads. And no second
/// flush, because it could succeed although data was lost.
fn check_failed(server: &mut Server) {
    assert_eq!(reply(server, "GET before"), "$1\r\n1\r\n");
    for line in [
        "SET x 1",
        "INCR n",
        "DEL before",
        "FLUSHDB",
        "EXPIRE before 1",
        "MSET a 1",
    ] {
        let got = reply(server, line);
        assert!(got.starts_with(REFUSED), "{line}: {got}");
    }
    assert_eq!(reply(server, "GET before"), "$1\r\n1\r\n");
    assert_eq!(reply(server, "PING"), "+PONG\r\n");
    server.assert_not_spinning();
}

#[test]
fn a_failed_flush_refuses_writes_and_is_never_retried() {
    // The second flush fails; all others would work.
    let folder = Folder::new();
    let (mut server, trace) = folder.start_traced("always", "fdatasync:error=EIO:when=2");
    assert_eq!(reply(&server, "SET before 1"), "+OK\r\n");
    // Only the replies to writes change; the others in between stay.
    let input = [
        words("PING"),
        words("SET lost 1"),
        words("GET before"),
        words("INCR n"),
    ];
    let got = String::from_utf8(exchange(server.addr, &input.concat())).unwrap();
    assert_eq!(got, format!("+PONG\r\n{NOT_SAVED}$1\r\n1\r\n{NOT_SAVED}"));
    check_failed(&mut server);
    assert_ne!(
        server.stop("TERM"),
        Some(0),
        "the exit code must show the problem"
    );
    let trace = std::fs::read_to_string(trace).unwrap();
    assert_eq!(trace.matches("fdatasync(").count(), 2, "{trace}");

    // In everysec mode the same happens a moment later.
    let folder = Folder::new();
    let (mut server, _) = folder.start_traced("everysec", "fdatasync:error=EIO:when=1");
    assert_eq!(reply(&server, "SET before 1"), "+OK\r\n");
    eventually("the failed flush is noticed", || {
        reply(&server, "SET x 1").starts_with(REFUSED)
    });
    check_failed(&mut server);
}

#[test]
fn a_full_disk_refuses_writes_and_loses_nothing_confirmed() {
    for fsync in ["always", "everysec"] {
        let folder = Folder::new();
        // Write 1 is the file header, write 2 is "SET before 1".
        let (mut server, _) = folder.start_traced(fsync, "write:error=ENOSPC:when=3+");
        assert_eq!(reply(&server, "SET before 1"), "+OK\r\n");
        assert_eq!(reply(&server, "SET lost 1"), NOT_SAVED);
        check_failed(&mut server);
        drop(server);

        // With space again, a restart brings back what was confirmed.
        let server = folder.start(fsync);
        assert_eq!(
            reply(&server, "MGET before lost"),
            "*2\r\n$1\r\n1\r\n$-1\r\n"
        );
        assert_eq!(reply(&server, "SET x 1"), "+OK\r\n");
    }
}
