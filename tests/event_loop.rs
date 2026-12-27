//! Many clients at once, and clients that behave badly. In every test, other
//! clients must keep working.

mod common;

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use common::{PROGRAM, Server, ask, connect, encode, eventually, exchange, expect, words};

const MIB: usize = 1024 * 1024;

/// Sends until the server stops taking input, or everything is sent. Returns
/// the number of bytes sent.
fn send_until_blocked(stream: &mut TcpStream, input: &[u8]) -> usize {
    stream
        .set_write_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut sent = 0;
    while sent < input.len() {
        match stream.write(&input[sent..]) {
            Ok(n) => sent += n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
            Err(e) => panic!("{e}"),
        }
    }
    sent
}

/// True once the server has closed this connection.
fn is_closed(stream: &mut TcpStream) -> bool {
    match stream.read(&mut [0; 1024]) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
    }
}

#[test]
fn a_thousand_idle_and_fifty_busy_clients() {
    let server = Server::start();
    let empty = server.memory_kib();
    let mut idle: Vec<TcpStream> = (0..1000).map(|_| connect(server.addr)).collect();
    for stream in &mut idle {
        ask(stream, "PING", "+PONG\r\n");
    }
    let with_idle = server.memory_kib();

    let start = Instant::now();
    thread::scope(|scope| {
        for client in 0..50 {
            let mut stream = connect(server.addr);
            scope.spawn(move || {
                for n in 1..=400 {
                    ask(
                        &mut stream,
                        &format!("INCR count:{client}"),
                        &format!(":{n}\r\n"),
                    );
                    ask(&mut stream, &format!("SET key:{client} {n:06}"), "+OK\r\n");
                    ask(
                        &mut stream,
                        &format!("GET key:{client}"),
                        &format!("$6\r\n{n:06}\r\n"),
                    );
                }
            });
        }
    });
    let busy_time = start.elapsed();
    let with_busy = server.memory_kib();

    for stream in &mut idle {
        ask(stream, "PING", "+PONG\r\n");
    }
    println!(
        "memory: {empty} KiB empty, {with_idle} KiB with 1,000 idle clients \
         ({:.1} KiB each), {with_busy} KiB with 50 busy ones too; 60,000 requests in {busy_time:?}",
        (with_idle - empty) as f64 / 1000.0
    );
    assert!(
        with_idle - empty < 4 * 1000,
        "idle clients use too much memory"
    );
    server.assert_not_spinning();
}

#[test]
fn a_client_that_never_reads() {
    let server = Server::start();
    let value = vec![b'v'; MIB];
    let mut other = connect(server.addr);
    other
        .write_all(&encode(&[b"SET", &b"big"[..], &value]))
        .unwrap();
    expect(&mut other, b"+OK\r\n");
    let before = server.memory_kib();

    // Would need 2 GB of replies if the server kept running the commands.
    let requests = words("GET big").repeat(2000);
    let mut greedy = connect(server.addr);
    greedy.write_all(&requests).unwrap();
    for _ in 0..200 {
        ask(&mut other, "PING", "+PONG\r\n");
    }
    // It keeps sending. The server must stop reading at some point.
    let more = words("PING").repeat(5_000_000);
    let sent = send_until_blocked(&mut greedy, &more);
    assert!(
        sent < more.len() / 2,
        "the server read {sent} bytes without sending replies"
    );
    for n in 1..=200 {
        ask(&mut other, "INCR n", &format!(":{n}\r\n"));
    }
    let used = server.memory_kib() - before;
    assert!(
        used < 8 * 1024,
        "{used} KiB for one client that does not read"
    );
    server.assert_not_spinning();

    // Leaving with everything unread must free the connection.
    let files = server.open_files();
    drop(greedy);
    eventually("connection freed", || server.open_files() == files - 1);
    ask(&mut other, "PING", "+PONG\r\n");
}

#[test]
fn a_slow_reader_gets_every_reply_in_the_end() {
    let server = Server::start();
    let value: Vec<u8> = (0..MIB).map(|n| (n % 251) as u8).collect();
    let mut slow = connect(server.addr);
    slow.write_all(&encode(&[b"SET", &b"big"[..], &value]))
        .unwrap();
    expect(&mut slow, b"+OK\r\n");
    slow.write_all(&words("GET big").repeat(50)).unwrap();
    slow.write_all(&words("INCR done")).unwrap();
    thread::sleep(Duration::from_millis(300)); // the server is stuck by now
    let reply = [b"$1048576\r\n", &value[..], b"\r\n"].concat();
    for _ in 0..50 {
        expect(&mut slow, &reply);
    }
    expect(&mut slow, b":1\r\n");
    // The connection works normally again, and nothing is left behind.
    ask(&mut slow, "GET done", "$1\r\n1\r\n");
    server.assert_not_spinning();
}

#[test]
fn clients_that_leave_at_any_moment() {
    let server = Server::start();
    let mut other = connect(server.addr);
    ask(&mut other, "PING", "+PONG\r\n");
    let files = server.open_files();

    let command = words("SET key value");
    for cut in 0..=command.len() {
        connect(server.addr).write_all(&command[..cut]).unwrap();
        ask(&mut other, "PING", "+PONG\r\n");
    }
    // Leaving with unread replies resets the connection instead of closing it.
    for _ in 0..50 {
        connect(server.addr)
            .write_all(&words("ECHO unread").repeat(1000))
            .unwrap();
        ask(&mut other, "PING", "+PONG\r\n");
    }
    eventually("all connections freed", || server.open_files() == files);
    ask(&mut other, "GET key", "$5\r\nvalue\r\n");
    server.assert_not_spinning();
}

#[test]
fn a_client_that_only_stops_sending_still_gets_its_replies() {
    let server = Server::start();
    let mut stream = connect(server.addr);
    stream.write_all(&words("INCR n").repeat(3)).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    assert_eq!(reply, b":1\r\n:2\r\n:3\r\n");
}

#[test]
fn one_byte_at_a_time_while_others_work() {
    let server = Server::start();
    let mut slow = connect(server.addr);
    slow.set_nodelay(true).unwrap();
    let mut other = connect(server.addr);
    let input = [words("SET a hello"), words("GET a"), words("PING")].concat();
    for (n, byte) in input.iter().enumerate() {
        slow.write_all(&[*byte]).unwrap();
        ask(&mut other, "INCR n", &format!(":{}\r\n", n + 1));
    }
    expect(&mut slow, b"+OK\r\n$5\r\nhello\r\n+PONG\r\n");
}

#[test]
fn a_huge_pipeline_does_not_block_others() {
    let server = Server::start();
    let mut sender = connect(server.addr);
    let mut reader = sender.try_clone().unwrap();
    let count = 1_500_000;
    let input = words("PING").repeat(count);
    thread::scope(|scope| {
        scope.spawn(move || sender.write_all(&input).unwrap());
        let reading = scope.spawn(move || {
            let mut chunk = vec![0; MIB];
            let mut left = count * "+PONG\r\n".len();
            while left > 0 {
                left -= reader.read(&mut chunk).unwrap();
            }
        });
        let mut other = connect(server.addr);
        let (mut slowest, mut asked) = (Duration::ZERO, 0);
        while !reading.is_finished() {
            let start = Instant::now();
            ask(&mut other, "PING", "+PONG\r\n");
            slowest = slowest.max(start.elapsed());
            asked += 1;
        }
        println!("{asked} requests during a huge pipeline, the slowest took {slowest:?}");
        assert!(asked > 50, "only {asked} requests got through");
        assert!(
            slowest < Duration::from_millis(250),
            "one request took {slowest:?}"
        );
    });
}

/// Counts the system calls that send data, for 500 commands in one write.
#[test]
fn replies_to_a_batch_are_sent_together() {
    let log = std::env::temp_dir().join(format!("kvtest-strace-{}", std::process::id()));
    let server = Server::launch(
        Command::new("strace")
            .args(["-f", "-e", "trace=write,writev,sendto,sendmsg", "-o"])
            .arg(&log)
            .arg(PROGRAM),
    );
    let mut stream = connect(server.addr);
    stream.write_all(&words("PING").repeat(500)).unwrap();
    expect(&mut stream, &b"+PONG\r\n".repeat(500));
    let sends = || {
        let text = std::fs::read_to_string(&log).unwrap();
        text.lines().filter(|l| l.contains("+PONG")).count()
    };
    eventually("strace wrote its log", || sends() > 0);
    let sends = sends();
    // The server is strace's child, so it has to be stopped first.
    let _ = Command::new("pkill")
        .args(["-P", &server.pid().to_string()])
        .status();
    drop(server);
    std::fs::remove_file(&log).unwrap();
    assert!(sends <= 3, "500 replies took {sends} writes");
}

#[test]
fn client_limit() {
    let server = Server::start_with(&["--max-clients", "5"]);
    let mut clients: Vec<TcpStream> = (0..5).map(|_| connect(server.addr)).collect();
    for client in &mut clients {
        ask(client, "PING", "+PONG\r\n");
    }
    for _ in 0..20 {
        let mut refused = connect(server.addr);
        let mut reply = Vec::new();
        refused.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"-ERR max number of clients reached\r\n");
    }
    for client in &mut clients {
        ask(client, "PING", "+PONG\r\n");
    }
    // When one leaves, there is room again.
    let files = server.open_files();
    drop(clients.pop());
    eventually("place freed", || server.open_files() < files);
    ask(&mut connect(server.addr), "PING", "+PONG\r\n");
}

/// Starts a SET with a value of `size` bytes, but does not finish it.
fn unfinished_set(server: &Server, key: &str, size: usize) -> TcpStream {
    let mut stream = connect(server.addr);
    let header = format!("*3\r\n$3\r\nSET\r\n$1\r\n{key}\r\n${size}\r\n");
    stream.write_all(header.as_bytes()).unwrap();
    stream.write_all(&vec![b'v'; size]).unwrap();
    stream
}

#[test]
fn total_buffer_limit_disconnects_the_largest_client() {
    let limit = 16 * MIB;
    let server = Server::start_with(&["--max-buffers", &limit.to_string()]);
    let mut other = connect(server.addr);
    ask(&mut other, "PING", "+PONG\r\n");
    let before = server.memory_kib();
    let files = server.open_files();

    let mut small = unfinished_set(&server, "a", MIB);
    let mut largest = unfinished_set(&server, "b", 6 * MIB);
    let mut medium = unfinished_set(&server, "c", 3 * MIB);
    eventually("three clients connected", || {
        server.open_files() == files + 3
    });
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        server.open_files(),
        files + 3,
        "all three fit within the limit"
    );

    let mut last = unfinished_set(&server, "d", 3 * MIB);
    eventually("largest disconnected", || server.open_files() == files + 3);
    assert!(is_closed(&mut largest));
    for stream in [&mut small, &mut medium, &mut last] {
        stream.write_all(b"\r\n").unwrap();
        expect(stream, b"+OK\r\n");
    }
    ask(&mut other, "EXISTS a b c d", ":3\r\n");
    let used = server.memory_kib() - before;
    assert!(used < 2 * limit / 1024, "{used} KiB");
}

#[test]
fn many_greedy_clients_stay_within_the_total_limit() {
    let limit = 16 * MIB;
    let server = Server::start_with(&["--max-buffers", &limit.to_string()]);
    let mut other = connect(server.addr);
    let before = server.memory_kib();
    let mut greedy = Vec::new();
    for _ in 0..60 {
        let mut stream = connect(server.addr);
        // Without a total limit this would keep 60 x 2 MiB. Some of these are
        // disconnected while they send, so errors are expected here.
        let _ = stream.write_all(b"*2\r\n$4\r\nECHO\r\n$4000000\r\n");
        let _ = stream.write_all(&vec![b'v'; 2 * MIB]);
        greedy.push(stream);
        ask(&mut other, "PING", "+PONG\r\n");
    }
    let used = server.memory_kib() - before;
    println!("60 greedy clients with a 16 MiB limit: {used} KiB");
    assert!(used < 2 * limit / 1024, "{used} KiB");
    server.assert_not_spinning();
}

#[test]
fn large_buffers_are_given_back() {
    let server = Server::start();
    let before = server.memory_kib();
    let value = vec![b'v'; 4 * MIB];
    let mut clients: Vec<TcpStream> = (0..20).map(|_| connect(server.addr)).collect();
    for client in &mut clients {
        client.write_all(&encode(&[b"ECHO", &value[..]])).unwrap();
        expect(client, &[b"$4194304\r\n", &value[..], b"\r\n"].concat());
    }
    let used = server.memory_kib() - before;
    assert!(used < 40 * 1024, "20 idle clients keep {used} KiB");
    for client in &mut clients {
        ask(client, "PING", "+PONG\r\n");
    }
}

#[test]
fn running_out_of_open_files() {
    let server = Server::start();
    let mut first = connect(server.addr);
    ask(&mut first, "PING", "+PONG\r\n");
    // Allow three more files, while the server is running.
    let limit = server.open_files() + 3;
    let status = Command::new("prlimit")
        .args([
            "--pid",
            &server.pid().to_string(),
            &format!("--nofile={limit}:{limit}"),
        ])
        .status();
    assert!(status.unwrap().success());

    let mut clients: Vec<TcpStream> = (0..10).map(|_| connect(server.addr)).collect();
    for client in &mut clients[..3] {
        ask(client, "PING", "+PONG\r\n");
    }
    ask(&mut first, "PING", "+PONG\r\n");
    server.assert_not_spinning();
    // The others wait in the kernel's queue and are served when files are free.
    let mut waiting = clients.split_off(3);
    drop(clients);
    for client in &mut waiting[..3] {
        ask(client, "PING", "+PONG\r\n");
    }
    ask(&mut first, "PING", "+PONG\r\n");
}

#[test]
fn a_low_open_file_limit_lowers_the_client_limit() {
    let server = Server::launch(Command::new("sh").args([
        "-c",
        "ulimit -n 40; exec \"$0\" \"$@\"",
        PROGRAM,
    ]));
    let mut clients: Vec<TcpStream> = (0..8).map(|_| connect(server.addr)).collect();
    for client in &mut clients {
        ask(client, "PING", "+PONG\r\n");
    }
    let mut reply = Vec::new();
    connect(server.addr).read_to_end(&mut reply).unwrap();
    assert_eq!(reply, b"-ERR max number of clients reached\r\n");
}

#[test]
fn signals_stop_the_server_cleanly() {
    for signal in ["TERM", "INT"] {
        let mut server = Server::start();
        let mut client = connect(server.addr);
        ask(&mut client, "PING", "+PONG\r\n");
        assert_eq!(server.stop(signal), Some(0), "SIG{signal}");
        assert!(is_closed(&mut client));
    }
}

#[test]
fn quit_and_broken_input_send_all_replies_first() {
    let server = Server::start();
    for (last, want) in [
        (words("QUIT"), &b"+OK\r\n"[..]),
        (
            b"*1\r\n!".to_vec(),
            b"-ERR Protocol error: expected '$', got '!'\r\n",
        ),
    ] {
        let mut stream = connect(server.addr);
        stream
            .write_all(&[words("PING").repeat(1000), last].concat())
            .unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        assert!(reply == [&b"+PONG\r\n".repeat(1000), want].concat());
    }
    assert_eq!(exchange(server.addr, &words("PING")), b"+PONG\r\n");
}

#[test]
fn each_connection_has_its_own_protocol_and_name() {
    let server = Server::start();
    let (mut a, mut b) = (connect(server.addr), connect(server.addr));
    ask(&mut a, "CLIENT SETNAME a", "+OK\r\n");
    a.write_all(&words("HELLO 3")).unwrap();
    expect(&mut a, b"%7\r\n$6\r\nserver\r\n");
    ask(&mut b, "GET x", "$-1\r\n");
    ask(&mut b, "CLIENT GETNAME", "$-1\r\n");
}
