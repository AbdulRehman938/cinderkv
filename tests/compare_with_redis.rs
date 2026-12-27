//! Sends the same bytes to our server and to real Redis 8.12.2, and compares
//! the raw replies. Needs Docker.
//!
//! Known differences are listed in `DIFFERENT` with the exact replies of both
//! servers. If either side changes, the test fails and the list must be fixed.

mod common;

use std::io::{ErrorKind, Read, Write};
use std::net::SocketAddr;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{Server, connect, encode, exchange, words};
use proptest::prelude::*;
use proptest::test_runner::TestRunner;

/// Redis in a container with a name used only by this test run.
struct Redis {
    name: String,
    addr: SocketAddr,
}

fn docker(args: &[&str]) -> String {
    let output = Command::new("docker")
        .args(args)
        .output()
        .expect("docker is installed");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

impl Redis {
    fn start() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("kvtest-{}-{nanos}", std::process::id());
        // "timeout" ends the container even if this test is killed, and --rm
        // then removes it. The port is free, and only open on this computer.
        docker(&[
            "run",
            "-d",
            "--rm",
            "--name",
            &name,
            "-p",
            "127.0.0.1::6379",
            "redis:8.12.2",
            "timeout",
            "300",
            "redis-server",
            "--save",
            "",
            "--appendonly",
            "no",
            "--protected-mode",
            "no",
        ]);
        let mut redis = Self {
            name,
            addr: ([127, 0, 0, 1], 0).into(),
        };
        redis.addr = docker(&["port", &redis.name, "6379/tcp"])
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !redis.answers() {
            assert!(Instant::now() < deadline, "Redis did not start");
            std::thread::sleep(Duration::from_millis(100));
        }
        redis
    }

    fn answers(&self) -> bool {
        let Ok(mut stream) = std::net::TcpStream::connect(self.addr) else {
            return false;
        };
        let mut reply = [0; 7];
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        stream.write_all(b"*1\r\n$4\r\nPING\r\n").is_ok()
            && stream.read_exact(&mut reply).is_ok()
            && &reply == b"+PONG\r\n"
    }
}

impl Drop for Redis {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-fv", &self.name])
            .output();
    }
}

/// Sends bytes without an end marker, and returns what arrives within half a
/// second: for input after which a server may simply wait for more.
fn reply_so_far(addr: SocketAddr, input: &[u8]) -> Vec<u8> {
    let mut stream = connect(addr);
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    stream.write_all(input).unwrap();
    let mut reply = Vec::new();
    match stream.read_to_end(&mut reply) {
        Ok(_) => {}
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
        Err(e) => panic!("{e}"),
    }
    reply
}

/// Makes raw bytes readable: line ends become \r\n and so on.
fn text(bytes: &[u8]) -> String {
    bytes.escape_ascii().to_string().replace(r"\'", "'")
}

/// Commands that must give identical replies, run in this order.
const SAME: &[&str] = &[
    "FLUSHDB",
    "PING",
    "ping",
    "PING hi",
    "PING a b",
    "ECHO hi",
    "ECHO",
    "ECHO a b",
    "SET a 1",
    "GET a",
    "GET none",
    "GET",
    "GET a b",
    "SET",
    "SET a",
    "GeT a",
    "SET a 2 NX",
    "SET a 2 XX",
    "SET new 1 XX",
    "SET new 1 NX",
    "SET a 9 nx xx",
    "SET a 9 NX NX",
    "SET a 9 XX XX",
    "SET a 9 BOGUS",
    "GET a",
    "MGET a new none a",
    "MGET",
    "MSET x 1 y 2 x 3",
    "MGET x y",
    "MSET x",
    "MSET x 1 y",
    "MSET",
    "EXISTS x x none",
    "EXISTS",
    "DEL x x none",
    "DEL",
    "DEL none",
    "DBSIZE",
    "DBSIZE a",
    "INCR n",
    "INCR n",
    "DECR n",
    "GET n",
    "DECR m",
    "INCR",
    "INCR n n",
    "DECR",
    "DECR n n",
    "SET n 9223372036854775807",
    "INCR n",
    "GET n",
    "SET n -9223372036854775808",
    "DECR n",
    "SET n 9223372036854775808",
    "INCR n",
    "SET n abc",
    "INCR n",
    "SET n 1.0",
    "INCR n",
    "SET n 01",
    "INCR n",
    "SET n +1",
    "INCR n",
    "SET n -0",
    "INCR n",
    "SET n ",
    "INCR n",
    "NOPE",
    "nope a b",
    "NOPE a b c d e f g h i j k l m n o p q r s t u v w x y z a b c d e f g h",
    "FLUSHDB BOGUS",
    "FLUSHDB ASYNC SYNC",
    "DBSIZE",
    "FLUSHDB async",
    "DBSIZE",
    "FLUSHDB SYNC",
    "SET t 1 EX 100",
    "TTL t",
    "SET t 1 ex 100 EX 200",
    "TTL t",
    "INCR t",
    "TTL t",
    "SET t 9 NX EX 5",
    "TTL t",
    "SET t 1 XX PX 300000",
    "TTL t",
    "SET t 1",
    "TTL t",
    "PTTL t",
    "SET t 1 EX 10 PX 10",
    "SET t 1 EX",
    "SET t 1 EX x",
    "SET t 1 EX x BOGUS",
    "SET t 1 NX EX 0",
    "SET none 1 XX EX -1",
    "SET t 1 PX 0",
    "SET t 1 EX 9223372036854775",
    "SET t 1 EX 9223372036854775807",
    "SET t 1 PX 9223372036854775807",
    "TTL none",
    "PTTL none",
    "PERSIST none",
    "PERSIST t",
    "EXPIRE t 100",
    "EXPIRE t 200 NX",
    "EXPIRE t 200 nx NX",
    "TTL t",
    "PERSIST t",
    "TTL t",
    "PEXPIRE t 200000 NX",
    "TTL t",
    "MSET t 5",
    "TTL t",
    "EXPIRE none 10",
    "EXPIRE none x",
    "EXPIRE none 10 BOGUS",
    "EXPIRE t x BOGUS",
    "EXPIRE t x",
    "EXPIRE t 9223372036854775807",
    "EXPIRE t 9223372036854775",
    "EXPIRE t -9223372036854775808",
    "PEXPIRE t 9223372036854775807",
    "EXPIRE",
    "EXPIRE t",
    "PEXPIRE t",
    "TTL",
    "TTL t t",
    "PTTL",
    "PERSIST",
    "EXISTS t",
    "PEXPIRE t -9223372036854775808",
    "EXISTS t",
    "SET t 1",
    "EXPIRE t 0",
    "EXISTS t",
    "SET t 1 PX 1",
    "FLUSHDB",
];

/// Raw input that must give identical replies.
const SAME_RAW: &[&[u8]] = &[
    b"*0\r\n",
    b"*-1\r\n",
    b"*-7\r\n",
    b"*0\r\n*1\r\n$4\r\nPING\r\n",
    b"*3\r\n$3\r\nSET\r\n$2\r\n\r\n\r\n$3\r\n\0\r\n\r\n*2\r\n$3\r\nGET\r\n$2\r\n\r\n\r\n",
    b"*3\r\n$3\r\nSET\r\n$0\r\n\r\n$0\r\n\r\n*2\r\n$3\r\nGET\r\n$0\r\n\r\n",
    b"*3\r\n$3\r\nSET\r\n$1\r\nn\r\n$2\r\n 1\r\n*2\r\n$4\r\nINCR\r\n$1\r\nn\r\n",
    b"*1\r\n$0\r\n\r\n",
    b"*2\r\n$2\r\n\xff\xfe\r\n$2\r\n\r\n\r\n",
    b"*3\r\n$5\r\nNO\0PE\r\n$3\r\na\0b\r\n$1\r\nc\r\n",
    b"*x\r\n",
    b"*\r\n",
    b"*01\r\n",
    b"*+1\r\n",
    b"*99999999999999999999\r\n",
    b"*1\r\nPING\r\n",
    b"*1\r\n$x\r\n",
    b"*1\r\n$\r\n",
    b"*1\r\n$-1\r\n",
    b"*1\r\n$99999999999\r\n",
    b"*1\r\n$4\r\nPING\r\n*1\r\n$x\r\n*1\r\n$4\r\nPING\r\n",
];

/// Several commands on one connection, because they depend on each other.
/// Lines are separated by "/".
const SAME_CONVERSATIONS: &[&str] = &[
    "CLIENT GETNAME/CLIENT SETNAME me/client getname/CLIENT SETNAME a\nb/CLIENT GETNAME",
    "CLIENT SETNAME me/CLIENT SETNAME /CLIENT GETNAME",
    "CLIENT/CLIENT ID a/CLIENT GETNAME a/CLIENT SETNAME/CLIENT SETNAME a b/CLIENT NOPE/client nope a",
    "CLIENT SETINFO/CLIENT SETINFO LIB-NAME/CLIENT SETINFO LIB-NAME x/CLIENT SETINFO lib-ver 1.0",
    "CLIENT SETINFO LIB-NAME a\tb/CLIENT SETINFO LIB-VER \u{e9}/CLIENT SETINFO FOO x",
    "CLIENT MAINT_NOTIFICATIONS ON moving-endpoint-type internal-ip",
    "HELLO 4/HELLO 1/HELLO x/HELLO 03/HELLO -3/HELLO 9 BOGUS/GET none",
    "HELLO 3 AUTH/HELLO 3 AUTH a/HELLO 3 SETNAME/HELLO 3 BOGUS/HELLO 3 SETNAME a\nb",
    "HELLO 3 SETNAME a BOGUS/GET none/hello 3 setname",
    "SELECT 0/SELECT -1/SELECT 16/SELECT x/SELECT 00/SELECT/SELECT 0 0/AUTH",
    "INFO nosuch",
    "PING/QUIT/PING",
    "PING/quit a b/PING",
];

struct Different {
    why: &'static str,
    input: &'static [u8],
    ours: &'static str,
    redis: &'static str,
}

const DIFFERENT: &[Different] = &[
    Different {
        why: "EXPIRE and PEXPIRE know only NX, not XX, GT and LT",
        input: b"*4\r\n$6\r\nEXPIRE\r\n$1\r\nk\r\n$3\r\n100\r\n$2\r\nXX\r\n",
        ours: r"-ERR Unsupported option XX\r\n",
        redis: r":0\r\n",
    },
    Different {
        why: "other SET options (GET, KEEPTTL, EXAT, ...) are not in v0.1",
        input: b"*4\r\n$3\r\nSET\r\n$1\r\nk\r\n$1\r\nw\r\n$3\r\nGET\r\n",
        ours: r"-ERR syntax error\r\n",
        redis: r"$-1\r\n",
    },
    Different {
        why: "plain-text (inline) commands are not supported",
        input: b"PING\r\n",
        ours: r"-ERR Protocol error: expected '*', got 'P'\r\n",
        redis: r"+PONG\r\n",
    },
    Different {
        why: "we check the line end after each argument; Redis does not",
        input: b"*1\r\n$4\r\nPINGxx",
        ours: r"-ERR Protocol error: expected CRLF after argument\r\n",
        redis: r"+PONG\r\n",
    },
    Different {
        why: "our arguments are limited to 16 MiB; Redis allows 512 MB",
        input: b"*1\r\n$16777217\r\n",
        ours: r"-ERR Protocol error: invalid bulk length\r\n",
        redis: "",
    },
    Different {
        why: "our commands are limited to 1,048,576 arguments",
        input: b"*1048577\r\n",
        ours: r"-ERR Protocol error: invalid multibulk length\r\n",
        redis: "",
    },
    Different {
        why: "our count and length lines are limited to 32 bytes",
        input: b"*11111111111111111111111111111111",
        ours: r"-ERR Protocol error: invalid multibulk length\r\n",
        redis: "",
    },
    Different {
        why: "there is one database; Redis has 16 by default",
        input: b"*2\r\n$6\r\nSELECT\r\n$1\r\n1\r\n",
        ours: r"-ERR DB index is out of range\r\n",
        redis: r"+OK\r\n",
    },
    Different {
        why: "AUTH is always refused; Redis accepts any password for its default user",
        input: b"*3\r\n$4\r\nAUTH\r\n$7\r\ndefault\r\n$2\r\npw\r\n",
        ours: r"-ERR AUTH is not supported: this server has no password\r\n",
        redis: r"+OK\r\n",
    },
    Different {
        why: "COMMAND is not supported: neither Node client sends it",
        input: b"*2\r\n$7\r\nCOMMAND\r\n$5\r\nCOUNT\r\n",
        ours: r"-ERR unknown command 'COMMAND', with args beginning with: 'COUNT' \r\n",
        redis: r":316\r\n",
    },
    Different {
        why: "CLIENT supports only ID, GETNAME, SETNAME and SETINFO",
        input: b"*3\r\n$6\r\nCLIENT\r\n$8\r\nNO-EVICT\r\n$3\r\noff\r\n",
        ours: r"-ERR unknown subcommand 'NO-EVICT'. Try CLIENT HELP.\r\n",
        redis: r"+OK\r\n",
    },
];

/// Sends `HELLO <version>` first, and returns the reply to it and the replies
/// to the rest.
fn after_hello(addr: SocketAddr, version: &str, input: &[u8]) -> (String, Vec<u8>) {
    let start = [
        words(&format!("HELLO {version}")),
        words("ECHO after-hello"),
    ]
    .concat();
    let reply = exchange(addr, &[&start, input].concat());
    let marker = b"$11\r\nafter-hello\r\n";
    let at = reply
        .windows(marker.len())
        .position(|w| w == marker)
        .expect("HELLO was accepted");
    (text(&reply[..at]), reply[at + marker.len()..].to_vec())
}

/// The HELLO reply without the parts that must differ: server name, version,
/// connection id and the list of modules.
fn common_part_of_hello(reply: &str) -> String {
    let mut parts: Vec<&str> = reply.split(r"\r\n").collect();
    let value_of = |parts: &[&str], key: &str| parts.iter().position(|p| *p == key).unwrap() + 1;
    for key in ["server", "version"] {
        let at = value_of(&parts, key);
        parts[at] = "length";
        parts[at + 1] = "value";
    }
    let at = value_of(&parts, "id");
    assert!(parts[at].starts_with(':'));
    parts[at] = "id";
    let at = value_of(&parts, "modules");
    assert!(parts[at].starts_with('*'));
    parts.truncate(at);
    parts.join(" ")
}

/// Random commands on few keys, so that they often hit existing ones.
fn random_command() -> impl Strategy<Value = Vec<u8>> {
    let key = || prop::sample::select(vec!["a", "b", "c", "d"]).prop_map(|k| k.as_bytes().to_vec());
    let value = prop_oneof![
        prop::collection::vec(any::<u8>(), 0..10),
        (-3i64..3).prop_map(|n| n.to_string().into_bytes()),
        prop::sample::select(vec![i64::MAX, i64::MIN]).prop_map(|n| n.to_string().into_bytes()),
    ];
    let name = |names: &[&'static str]| {
        prop::sample::select(names.to_vec()).prop_map(|n| n.as_bytes().to_vec())
    };
    let option = name(&["NX", "XX", "nx", "BOGUS"]);
    prop_oneof![
        4 => (key(), value.clone(), prop::collection::vec(option, 0..2)).prop_map(|(k, v, o)| {
            [vec![b"SET".to_vec(), k, v], o].concat()
        }),
        2 => prop::collection::vec((key(), value.clone()), 1..4).prop_map(|pairs| {
            let mut args = vec![b"MSET".to_vec()];
            args.extend(pairs.into_iter().flat_map(|(k, v)| [k, v]));
            args
        }),
        // Any number of arguments, so wrong counts are compared as well.
        6 => (
            name(&["GET", "DEL", "EXISTS", "INCR", "DECR", "MGET", "DBSIZE", "PING", "ECHO", "mset"]),
            prop::collection::vec(key(), 0..4),
        ).prop_map(|(n, keys)| [vec![n], keys].concat()),
        // The times are far apart, so that both servers round them equally.
        2 => (key(), value.clone(), name(&["EX", "ex", "BOGUS"]), name(&["100", "9000", "0", "x"]))
            .prop_map(|(k, v, o, n)| vec![b"SET".to_vec(), k, v, o, n]),
        3 => (
            name(&["EXPIRE", "PEXPIRE"]),
            key(),
            name(&["100000", "9000000", "0", "-1", "x"]),
            prop::collection::vec(name(&["NX", "nx", "BOGUS"]), 0..2),
        ).prop_map(|(c, k, n, o)| [vec![c, k, n], o].concat()),
        3 => (name(&["TTL", "PERSIST"]), key()).prop_map(|(c, k)| vec![c, k]),
        1 => prop::collection::vec(value, 1..4),
    ]
    .prop_map(|args| encode(&args))
}

#[test]
fn replies_match_redis_8_12_2() {
    let redis = Redis::start();
    let ours = Server::start();

    for line in SAME {
        let input = words(line);
        let (a, b) = (exchange(ours.addr, &input), exchange(redis.addr, &input));
        assert_eq!(
            text(&a),
            text(&b),
            "ours (left) and Redis (right) differ for: {line}"
        );
        assert!(!a.is_empty(), "{line}");
    }
    for input in SAME_RAW {
        let (a, b) = (exchange(ours.addr, input), exchange(redis.addr, input));
        assert_eq!(
            text(&a),
            text(&b),
            "ours (left) and Redis (right) differ for: {}",
            text(input)
        );
    }
    // Error texts are cut at about 128 bytes, at the same place as Redis.
    for lengths in [
        [200, 200, 1],
        [1, 200, 1],
        [1, 124, 9],
        [1, 125, 9],
        [128, 60, 90],
    ] {
        let input = encode(&lengths.map(|n| vec![b'z'; n]));
        let (a, b) = (exchange(ours.addr, &input), exchange(redis.addr, &input));
        assert_eq!(text(&a), text(&b), "argument lengths {lengths:?}");
    }
    for case in DIFFERENT {
        let a = text(&reply_so_far(ours.addr, case.input));
        let b = text(&reply_so_far(redis.addr, case.input));
        assert_eq!(
            (&a[..], &b[..]),
            (case.ours, case.redis),
            "(ours, Redis): {}",
            case.why
        );
    }

    // HELLO itself: same type, same fields in the same order, same values.
    for version in ["2", "3"] {
        let (a, _) = after_hello(ours.addr, version, b"");
        let (b, _) = after_hello(redis.addr, version, b"");
        assert_eq!(
            common_part_of_hello(&a),
            common_part_of_hello(&b),
            "HELLO {version}"
        );
    }
    // Every command from the lists again, but now with RESP3 replies.
    for line in SAME {
        let input = words(line);
        let (_, a) = after_hello(ours.addr, "3", &input);
        let (_, b) = after_hello(redis.addr, "3", &input);
        assert_eq!(
            text(&a),
            text(&b),
            "ours (left) and Redis (right) differ in RESP3 for: {line}"
        );
    }
    for lines in SAME_CONVERSATIONS {
        let input: Vec<u8> = lines.split('/').flat_map(words).collect();
        let (a, b) = (exchange(ours.addr, &input), exchange(redis.addr, &input));
        assert_eq!(
            text(&a),
            text(&b),
            "ours (left) and Redis (right) differ for: {lines}"
        );
        let (_, a) = after_hello(ours.addr, "3", &input);
        let (_, b) = after_hello(redis.addr, "3", &input);
        assert_eq!(
            text(&a),
            text(&b),
            "ours (left) and Redis (right) differ in RESP3: {lines}"
        );
    }
    // A password in HELLO: we refuse, Redis accepts any for its default user.
    let input = words("HELLO 3 AUTH default pw");
    assert_eq!(
        text(&exchange(ours.addr, &input)),
        r"-ERR AUTH is not supported: this server has no password\r\n"
    );
    assert!(exchange(redis.addr, &input).starts_with(b"%7\r\n"));

    // Random batches, each starting from an empty database.
    let batches = prop::collection::vec(random_command(), 1..40);
    TestRunner::new(ProptestConfig::with_cases(300))
        .run(&(batches, any::<bool>()), |(commands, resp3)| {
            let input = [words("FLUSHDB"), commands.concat()].concat();
            let version = if resp3 { "3" } else { "2" };
            let (_, a) = after_hello(ours.addr, version, &input);
            let (_, b) = after_hello(redis.addr, version, &input);
            prop_assert_eq!(text(&a), text(&b), "ours (left) and Redis (right) differ");
            Ok(())
        })
        .unwrap();

    println!(
        "{} commands (RESP2 and RESP3), {} conversations (both), {} raw inputs and 300 random \
         batches (mixed) identical; {} known differences",
        SAME.len(),
        SAME_CONVERSATIONS.len(),
        SAME_RAW.len(),
        DIFFERENT.len() + 1
    );
}
