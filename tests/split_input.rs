//! The network may cut the input anywhere. These tests check that the replies
//! never depend on where, and that random input cannot crash the server.

mod common;

use common::{encode, words};
use kv_server::cmd::Db;
use kv_server::resp::{Parsed, Parser};
use kv_server::session::{Session, Step};
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;

/// Every command at least once, with successes and errors.
const SCRIPT: &[&str] = &[
    "PING",
    "PING hi",
    "ECHO hi",
    "SET a 1",
    "SET a 2 NX",
    "SET a 3 XX",
    "SET a 4 EX 5",
    "GET a",
    "GET none",
    "INCR a",
    "DECR a",
    "SET t text",
    "INCR t",
    "MSET b 1 c 2",
    "MGET a none b c",
    "EXISTS a b none",
    "DBSIZE",
    "DEL a none",
    "FLUSHDB",
    "DBSIZE",
    "GET",
    "NOPE x",
];

/// Feeds the pieces one by one. Returns all replies, and whether the session
/// asked to close the connection.
fn replies<'a>(pieces: impl IntoIterator<Item = &'a [u8]>) -> (Vec<u8>, bool) {
    let (mut session, mut db, mut out) = (Session::default(), Db::default(), Vec::new());
    for piece in pieces {
        session.feed(piece);
        loop {
            match session.step(&mut db, &mut out) {
                Step::Ran => {}
                Step::NeedInput => break,
                Step::Close => return (out, true),
            }
        }
    }
    (out, false)
}

#[test]
fn every_command_one_byte_at_a_time() {
    for line in SCRIPT {
        let input = words(line);
        let whole = replies([&input[..]]);
        assert!(!whole.0.is_empty() && !whole.1, "{line}");
        assert_eq!(replies(input.chunks(1)), whole, "{line}");
    }
}

#[test]
fn whole_script_one_byte_at_a_time_and_in_one_read() {
    let input: Vec<u8> = SCRIPT.iter().flat_map(|line| words(line)).collect();
    let expected = "+PONG\r\n$2\r\nhi\r\n$2\r\nhi\r\n+OK\r\n$-1\r\n+OK\r\n\
        -ERR SET options EX and PX are not supported yet\r\n$1\r\n3\r\n$-1\r\n:4\r\n:3\r\n+OK\r\n\
        -ERR value is not an integer or out of range\r\n+OK\r\n\
        *4\r\n$1\r\n3\r\n$-1\r\n$1\r\n1\r\n$1\r\n2\r\n:2\r\n:4\r\n:1\r\n+OK\r\n:0\r\n\
        -ERR wrong number of arguments for 'get' command\r\n\
        -ERR unknown command 'NOPE', with args beginning with: 'x' \r\n";
    let (whole, closed) = replies([&input[..]]);
    assert_eq!(String::from_utf8(whole.clone()).unwrap(), expected);
    assert!(!closed);
    assert_eq!(replies(input.chunks(1)), (whole, false));
}

#[test]
fn replies_before_broken_input_are_kept() {
    let input = [words("SET a 1"), b"*1\r\n$x\r\n".to_vec(), words("GET a")].concat();
    let want = (
        b"+OK\r\n-ERR Protocol error: invalid bulk length\r\n".to_vec(),
        true,
    );
    assert_eq!(replies([&input[..]]), want);
    assert_eq!(replies(input.chunks(1)), want);
}

/// Cuts `input` at the given places.
fn split<'a>(input: &'a [u8], cuts: &[prop::sample::Index]) -> Vec<&'a [u8]> {
    let mut at: Vec<usize> = cuts.iter().map(|c| c.index(input.len() + 1)).collect();
    at.extend([0, input.len()]);
    at.sort_unstable();
    at.windows(2).map(|w| &input[w[0]..w[1]]).collect()
}

fn any_args() -> impl Strategy<Value = Vec<Vec<u8>>> {
    prop::collection::vec(prop::collection::vec(any::<u8>(), 0..20), 1..6)
}

/// Bytes that look like the protocol, so random input gets past the first byte.
fn almost_protocol() -> impl Strategy<Value = Vec<u8>> {
    let piece = prop_oneof![
        Just(b"\r\n".to_vec()),
        Just(b"*".to_vec()),
        Just(b"$".to_vec()),
        Just(b"*1\r\n".to_vec()),
        Just(b"*2\r\n$3\r\nGET\r\n$1\r\n".to_vec()),
        Just(b"$4\r\nPING\r\n".to_vec()),
        any::<i64>().prop_map(|n| n.to_string().into_bytes()),
        prop::collection::vec(any::<u8>(), 0..4),
    ];
    prop::collection::vec(piece, 0..12).prop_map(|p| p.concat())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 2000,
        // Input that fails is saved next to this file and tried first next time.
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn parser_returns_exactly_what_was_encoded(args in any_args(), tail in any::<Vec<u8>>()) {
        let command = encode(&args);
        let input = [&command[..], &tail].concat();
        match Parser::default().parse(&input) {
            Parsed::Complete { args: got, used } => {
                prop_assert_eq!(got, args.iter().map(Vec::as_slice).collect::<Vec<_>>());
                prop_assert_eq!(used, command.len());
            }
            other => prop_assert!(false, "{:?}", other),
        }
    }

    #[test]
    fn random_splits_give_the_same_replies(
        commands in prop::collection::vec(
            prop_oneof![prop::sample::select(SCRIPT).prop_map(words), any_args().prop_map(|a| encode(&a))],
            1..12,
        ),
        cuts in any::<Vec<prop::sample::Index>>(),
    ) {
        let input = commands.concat();
        let whole = replies([&input[..]]);
        prop_assert!(!whole.1);
        prop_assert_eq!(replies(split(&input, &cuts)), whole);
    }

    #[test]
    fn random_bytes_never_crash(input in any::<Vec<u8>>()) {
        prop_assert_eq!(replies([&input[..]]), replies(input.chunks(1)));
    }

    #[test]
    fn damaged_protocol_never_crashes(
        input in almost_protocol(),
        cuts in any::<Vec<prop::sample::Index>>(),
    ) {
        let whole = replies([&input[..]]);
        prop_assert_eq!(&replies(split(&input, &cuts)), &whole);
        prop_assert_eq!(replies(input.chunks(1)), whole);
    }

    #[test]
    fn one_flipped_byte_never_crashes(
        line in prop::sample::select(SCRIPT), at in any::<prop::sample::Index>(), byte in any::<u8>(),
    ) {
        let mut input = words(line);
        let at = at.index(input.len());
        input[at] = byte;
        prop_assert_eq!(replies([&input[..]]), replies(input.chunks(1)));
    }
}
