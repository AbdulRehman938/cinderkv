//! Checks that the running server gives memory back, by itself and quietly.

mod common;

use std::io::Write;

use common::{Server, ask, connect, encode, eventually, expect};

const KEYS: usize = 200_000;
const MIB: usize = 1024;

/// Sends one command per key, many at a time, and checks all replies.
fn for_keys(
    server: &Server,
    keys: impl Iterator<Item = usize>,
    command: impl Fn(&str) -> Vec<u8>,
    reply: &str,
) {
    let mut stream = connect(server.addr);
    let keys: Vec<usize> = keys.collect();
    for some in keys.chunks(1000) {
        let input: Vec<u8> = some
            .iter()
            .flat_map(|n| command(&format!("key:{n}")))
            .collect();
        stream.write_all(&input).unwrap();
        expect(&mut stream, reply.repeat(some.len()).as_bytes());
    }
}

fn fill(server: &Server) {
    let value = "v".repeat(64);
    for_keys(
        server,
        0..KEYS,
        |key| encode(&["SET", key, &value]),
        "+OK\r\n",
    );
}

#[test]
fn deleting_most_keys_gives_memory_back() {
    let server = Server::start();
    let empty = server.memory_kib();
    fill(&server);
    let full = server.memory_kib() - empty;
    let deleted = (0..KEYS).filter(|n| n % 10 != 0);
    for_keys(&server, deleted, |key| encode(&["DEL", key]), ":1\r\n");
    eventually("most memory is given back", || {
        server.memory_kib() - empty < full / 2
    });

    let mut stream = connect(server.addr);
    ask(&mut stream, "DBSIZE", &format!(":{}\r\n", KEYS / 10));
    ask(&mut stream, "EXISTS key:10 key:11 key:199990", ":2\r\n");
    server.assert_not_spinning();
}

/// After FLUSHDB nobody sends anything, so only the idle server itself can free
/// the memory. It must also stop working once that is done.
#[test]
fn an_idle_server_finishes_flushdb() {
    let server = Server::start();
    let empty = server.memory_kib();
    fill(&server);
    let mut stream = connect(server.addr);
    ask(&mut stream, "FLUSHDB", "+OK\r\n");
    eventually("all memory is given back", || {
        server.memory_kib() < empty + 6 * MIB
    });
    server.assert_not_spinning();
    ask(&mut stream, "DBSIZE", ":0\r\n");
    ask(&mut stream, "SET key:1 new", "+OK\r\n");
    ask(&mut stream, "GET key:1", "$3\r\nnew\r\n");
    ask(&mut stream, "GET key:2", "$-1\r\n");
}

/// The first time is easy. Later rounds reuse memory that was freed before, and
/// that must be given back just as well.
#[test]
fn memory_is_given_back_every_time() {
    let server = Server::start();
    let empty = server.memory_kib();
    let mut stream = connect(server.addr);
    for round in 1..=3 {
        fill(&server);
        ask(&mut stream, "FLUSHDB", "+OK\r\n");
        eventually(&format!("memory is given back in round {round}"), || {
            server.memory_kib() < empty + 6 * MIB
        });
    }
}
