//! Runs the real server program and talks to it over the network.

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};

use common::{Server, connect, encode, exchange, words};

/// Runs redis-cli, optionally with input for its -x option, and returns what
/// it prints.
fn redis_cli(server: &Server, args: &[&str], stdin: Option<&[u8]>) -> Vec<u8> {
    let mut child = Command::new("redis-cli")
        .args(["-h", "127.0.0.1", "-p", &server.addr.port().to_string()])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("redis-cli is installed");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.unwrap_or_default())
        .unwrap();
    child.wait_with_output().unwrap().stdout
}

#[test]
fn every_command_with_redis_cli() {
    let server = Server::start();
    for (line, want) in [
        ("PING", "PONG\n"),
        ("ECHO hello", "hello\n"),
        ("SET name Ali", "OK\n"),
        ("GET name", "Ali\n"),
        ("SET name Sara NX", "\n"),
        ("SET name Sara XX", "OK\n"),
        ("GET name", "Sara\n"),
        ("SET temp x EX 100", "OK\n"),
        ("TTL temp", "100\n"),
        ("EXPIRE temp 50 NX", "0\n"),
        ("PEXPIRE temp 50000", "1\n"),
        ("PERSIST temp", "1\n"),
        ("PTTL temp", "-1\n"),
        ("DEL temp", "1\n"),
        ("GET missing", "\n"),
        ("INCR visits", "1\n"),
        ("INCR visits", "2\n"),
        ("DECR visits", "1\n"),
        (
            "INCR name",
            "ERR value is not an integer or out of range\n\n",
        ),
        ("MSET a 1 b 2", "OK\n"),
        ("MGET a missing b", "1\n\n2\n"),
        ("EXISTS a b missing", "2\n"),
        ("DEL a missing", "1\n"),
        ("DBSIZE", "3\n"),
        ("FLUSHDB", "OK\n"),
        ("DBSIZE", "0\n"),
    ] {
        let args: Vec<&str> = line.split(' ').collect();
        let got = String::from_utf8(redis_cli(&server, &args, None)).unwrap();
        assert_eq!(got, want, "{line}");
    }
}

#[test]
fn binary_and_empty_values_survive_redis_cli() {
    let server = Server::start();
    let all_bytes: Vec<u8> = (0..=255).collect();
    for value in [
        &b"line one\r\nline two\r\n"[..],
        b"\0\0a\0",
        b"",
        b"$5\r\nhello\r\n",
        &all_bytes,
    ] {
        assert_eq!(
            redis_cli(&server, &["-x", "SET", "key"], Some(value)),
            b"OK\n"
        );
        // redis-cli adds one line break after the value.
        assert_eq!(
            redis_cli(&server, &["GET", "key"], None),
            [value, b"\n"].concat()
        );
    }
}

#[test]
fn data_stays_when_the_client_leaves() {
    let server = Server::start();
    assert_eq!(exchange(server.addr, &words("SET a 1")), b"+OK\r\n");
    assert_eq!(exchange(server.addr, &words("GET a")), b"$1\r\n1\r\n");
}

#[test]
fn many_commands_in_one_write() {
    let server = Server::start();
    let count = 10_000;
    let want: String = (1..=count).map(|n| format!(":{n}\r\n")).collect();
    let got = exchange(server.addr, &words("INCR n").repeat(count));
    assert_eq!(String::from_utf8(got).unwrap(), want);
}

#[test]
fn large_value_over_the_network() {
    let server = Server::start();
    let value: Vec<u8> = (0..10_000_000u32).map(|n| (n % 251) as u8).collect();
    assert_eq!(
        exchange(server.addr, &encode(&[b"SET", &b"big"[..], &value])),
        b"+OK\r\n"
    );
    let want = [b"$10000000\r\n", &value[..], b"\r\n"].concat();
    assert!(
        exchange(server.addr, &words("GET big")) == want,
        "value changed"
    );
}

#[test]
fn broken_input_gets_an_error_and_a_closed_connection() {
    let server = Server::start();
    let mut stream = connect(server.addr);
    stream.write_all(b"*1\r\n$abc\r\n").unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap(); // returns only when it is closed
    assert_eq!(reply, b"-ERR Protocol error: invalid bulk length\r\n");
    assert_eq!(exchange(server.addr, &words("PING")), b"+PONG\r\n");
}

#[test]
fn a_client_leaving_mid_command_does_not_stop_the_server() {
    let server = Server::start();
    connect(server.addr)
        .write_all(b"*2\r\n$3\r\nGET\r\n$4\r\nna")
        .unwrap();
    assert_eq!(exchange(server.addr, &words("DBSIZE")), b":0\r\n");
}

#[test]
fn listens_on_127_0_0_1_only() {
    let server = Server::start();
    assert_eq!(server.addr.ip().to_string(), "127.0.0.1");
    // 127.0.0.2 is also this computer. It would connect if the server
    // listened on every address.
    assert!(TcpStream::connect(("127.0.0.2", server.addr.port())).is_err());
}

#[test]
fn bad_options_are_refused() {
    for args in [
        &["--port"][..],
        &["--port", "abc"],
        &["--port", "65536"],
        &["--bogus"],
        &["--bind"],
        &["--bind", "localhost"],
        &["--max-clients", "0"],
        &["--log-file"],
        &["--fsync", "always"],
        &["--log-file", "never-created", "--fsync", "sometimes"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_cinderkv"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("usage:"),
            "{args:?}"
        );
    }
}

#[test]
fn port_option_is_used_and_a_taken_port_is_an_error() {
    let server = Server::start();
    let port = server.addr.port().to_string();
    let output = Command::new(env!("CARGO_BIN_EXE_cinderkv"))
        .args(["--port", &port])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains(&format!("port {port}")));
}

/// 127.0.0.2 stands for "another address". The warning depends only on whether
/// the address can be reached from outside.
#[test]
fn bind_option_is_used_and_warns_when_others_could_connect() {
    for (address, reachable, warns) in [
        ("127.0.0.1", &["127.0.0.1"][..], false),
        ("127.0.0.2", &["127.0.0.2"], false),
        ("0.0.0.0", &["127.0.0.1", "127.0.0.2"], true),
    ] {
        let errors = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("bind-{}-{address}", std::process::id()));
        let file = std::fs::File::create(&errors).unwrap();
        let server = Server::launch(
            Command::new(common::PROGRAM)
                .args(["--bind", address])
                .stderr(file),
        );
        for ip in ["127.0.0.1", "127.0.0.2"] {
            let connected = TcpStream::connect((ip, server.addr.port())).is_ok();
            assert_eq!(
                connected,
                reachable.contains(&ip),
                "bound to {address}, asked {ip}"
            );
        }
        let text = std::fs::read_to_string(&errors).unwrap();
        std::fs::remove_file(&errors).unwrap();
        assert_eq!(text.contains("no password"), warns, "{address}: {text}");
    }
}
