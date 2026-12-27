//! The commands and the data they work on. Nothing here knows about sockets.

use std::collections::HashMap;

use crate::resp;

/// Largest `MGET` reply: 64 MiB. Without a limit, a tiny request that names one
/// big key a million times would make the server build a reply of many
/// terabytes in memory.
pub const MAX_REPLY_LEN: usize = 64 * 1024 * 1024;

/// All keys and values. Both are plain bytes, so any data is allowed.
#[derive(Debug, Default)]
pub struct Db {
    // Phase 4 replaces this with our own table.
    map: HashMap<Vec<u8>, Vec<u8>>,
}

/// The arguments of one command. `args[0]` is the command name.
type Args<'a> = &'a [&'a [u8]];

struct Command {
    name: &'static str,
    /// Allowed number of arguments, including the name.
    min_args: usize,
    max_args: usize,
    run: fn(&mut Db, Args, &mut Vec<u8>),
}

const ANY: usize = usize::MAX;

#[rustfmt::skip]
const COMMANDS: &[Command] = &[
    Command { name: "get",     min_args: 2, max_args: 2,   run: get },
    Command { name: "set",     min_args: 3, max_args: ANY, run: set },
    Command { name: "del",     min_args: 2, max_args: ANY, run: del },
    Command { name: "exists",  min_args: 2, max_args: ANY, run: exists },
    Command { name: "incr",    min_args: 2, max_args: 2,   run: incr },
    Command { name: "decr",    min_args: 2, max_args: 2,   run: decr },
    Command { name: "mget",    min_args: 2, max_args: ANY, run: mget },
    Command { name: "mset",    min_args: 3, max_args: ANY, run: mset },
    Command { name: "ping",    min_args: 1, max_args: 2,   run: ping },
    Command { name: "echo",    min_args: 2, max_args: 2,   run: echo },
    Command { name: "dbsize",  min_args: 1, max_args: 1,   run: dbsize },
    Command { name: "flushdb", min_args: 1, max_args: ANY, run: flushdb },
];

/// Runs one command and appends exactly one reply to `out`.
/// `args` must not be empty.
pub fn execute(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    let name = args[0];
    let found = COMMANDS
        .iter()
        .find(|c| c.name.as_bytes().eq_ignore_ascii_case(name));
    match found {
        None => unknown_command(args, out),
        Some(c) if args.len() < c.min_args || args.len() > c.max_args => {
            wrong_arg_count(c.name, out);
        }
        Some(c) => (c.run)(db, args, out),
    }
}

/// Names the command and its first arguments, cut to about 128 bytes, so that
/// an error can never become a huge reply. Like Redis, it shows text only up to
/// the first zero byte, and leaves out the last part if there are no arguments.
fn unknown_command(args: Args, out: &mut Vec<u8>) {
    const LIMIT: usize = 128;
    let cut = |bytes: &[u8], max: usize| -> Vec<u8> {
        bytes
            .iter()
            .copied()
            .take_while(|&b| b != 0)
            .take(max)
            .collect()
    };

    let mut shown = Vec::new();
    for arg in &args[1..] {
        if shown.len() >= LIMIT {
            break;
        }
        let part = cut(arg, LIMIT - shown.len());
        shown.push(b'\'');
        shown.extend(part);
        shown.extend(b"' ");
    }
    let mut message = [b"ERR unknown command '", &cut(args[0], LIMIT)[..], b"'"].concat();
    if args.len() > 1 {
        message.extend_from_slice(b", with args beginning with: ");
        message.extend(shown);
    }
    resp::write_error(out, &message);
}

fn wrong_arg_count(name: &str, out: &mut Vec<u8>) {
    let message = format!("ERR wrong number of arguments for '{name}' command");
    resp::write_error(out, message.as_bytes());
}

fn ping(_: &mut Db, args: Args, out: &mut Vec<u8>) {
    match args.get(1) {
        Some(message) => resp::write_bulk(out, message),
        None => resp::write_simple(out, "PONG"),
    }
}

fn echo(_: &mut Db, args: Args, out: &mut Vec<u8>) {
    resp::write_bulk(out, args[1]);
}

fn get(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    match db.map.get(args[1]) {
        Some(value) => resp::write_bulk(out, value),
        None => resp::write_null(out),
    }
}

/// `SET key value [NX | XX]`. NX: only if the key is new. XX: only if it exists.
fn set(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    let (mut nx, mut xx) = (false, false);
    for option in &args[3..] {
        if option.eq_ignore_ascii_case(b"NX") {
            nx = true;
        } else if option.eq_ignore_ascii_case(b"XX") {
            xx = true;
        } else if option.eq_ignore_ascii_case(b"EX") || option.eq_ignore_ascii_case(b"PX") {
            // Phase 5 adds expiry. Ignoring the option would keep a key forever
            // that the client expects to disappear.
            resp::write_error(out, b"ERR SET options EX and PX are not supported yet");
            return;
        } else {
            resp::write_error(out, b"ERR syntax error");
            return;
        }
    }
    if nx && xx {
        resp::write_error(out, b"ERR syntax error");
        return;
    }

    let exists = db.map.contains_key(args[1]);
    if (nx && exists) || (xx && !exists) {
        resp::write_null(out);
        return;
    }
    db.map.insert(args[1].to_vec(), args[2].to_vec());
    resp::write_simple(out, "OK");
}

fn del(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    let removed = args[1..]
        .iter()
        .filter(|&&key| db.map.remove(key).is_some())
        .count();
    resp::write_int(out, removed as i64);
}

/// A key that is named twice counts twice, as in Redis.
fn exists(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    let found = args[1..]
        .iter()
        .filter(|&&key| db.map.contains_key(key))
        .count();
    resp::write_int(out, found as i64);
}

fn incr(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    add(db, args[1], 1, out);
}

fn decr(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    add(db, args[1], -1, out);
}

/// A missing key counts as 0. On any error the stored value stays as it was.
fn add(db: &mut Db, key: &[u8], amount: i64, out: &mut Vec<u8>) {
    let current = match db.map.get(key) {
        Some(value) => resp::parse_int(value),
        None => Some(0),
    };
    let Some(current) = current else {
        resp::write_error(out, b"ERR value is not an integer or out of range");
        return;
    };
    let Some(sum) = current.checked_add(amount) else {
        resp::write_error(out, b"ERR increment or decrement would overflow");
        return;
    };
    db.map.insert(key.to_vec(), sum.to_string().into_bytes());
    resp::write_int(out, sum);
}

fn mget(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    // 32 is more than the bytes around each value: "$<length>\r\n" and "\r\n".
    let size: usize = args[1..]
        .iter()
        .map(|&key| 32 + db.map.get(key).map_or(0, Vec::len))
        .sum();
    if size > MAX_REPLY_LEN {
        resp::write_error(out, b"ERR MGET reply would be larger than 64 MiB");
        return;
    }
    resp::write_array(out, args.len() - 1);
    for &key in &args[1..] {
        match db.map.get(key) {
            Some(value) => resp::write_bulk(out, value),
            None => resp::write_null(out),
        }
    }
}

fn mset(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    let (pairs, rest) = args[1..].as_chunks::<2>();
    if !rest.is_empty() {
        wrong_arg_count("mset", out);
        return;
    }
    for [key, value] in pairs {
        db.map.insert(key.to_vec(), value.to_vec());
    }
    resp::write_simple(out, "OK");
}

fn dbsize(db: &mut Db, _: Args, out: &mut Vec<u8>) {
    resp::write_int(out, db.map.len() as i64);
}

/// `FLUSHDB [ASYNC | SYNC]`. Both do the same here: with one thread there is
/// nothing to do in the background.
fn flushdb(db: &mut Db, args: Args, out: &mut Vec<u8>) {
    let ok = match args[1..] {
        [] => true,
        [mode] => mode.eq_ignore_ascii_case(b"ASYNC") || mode.eq_ignore_ascii_case(b"SYNC"),
        _ => false,
    };
    if !ok {
        resp::write_error(out, b"ERR syntax error");
        return;
    }
    db.map = HashMap::new(); // unlike clear(), this also frees the table
    resp::write_simple(out, "OK");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs commands written as words, and returns the reply to the last one.
    fn run(db: &mut Db, line: &str) -> String {
        let args: Vec<&[u8]> = line.split(' ').map(str::as_bytes).collect();
        run_bytes(db, &args)
    }

    fn run_bytes(db: &mut Db, args: &[&[u8]]) -> String {
        let mut out = Vec::new();
        execute(db, args, &mut out);
        String::from_utf8(out).expect("reply is text")
    }

    /// Checks a list of (command, expected reply) on one fresh database.
    fn check(steps: &[(&str, &str)]) {
        let mut db = Db::default();
        for (line, want) in steps {
            assert_eq!(run(&mut db, line), format!("{want}\r\n"), "{line}");
        }
    }

    const NOT_INT: &str = "-ERR value is not an integer or out of range";
    const OVERFLOW: &str = "-ERR increment or decrement would overflow";

    #[test]
    fn ping_and_echo() {
        check(&[
            ("PING", "+PONG"),
            ("ping hi", "$2\r\nhi"),
            ("Echo hi", "$2\r\nhi"),
        ]);
    }

    #[test]
    fn set_get_and_overwrite() {
        check(&[
            ("GET a", "$-1"),
            ("SET a 1", "+OK"),
            ("GET a", "$1\r\n1"),
            ("SET a two", "+OK"),
            ("GET a", "$3\r\ntwo"),
            ("GET A", "$-1"), // key names are case-sensitive
        ]);
    }

    #[test]
    fn set_nx_and_xx() {
        check(&[
            ("SET a 1 XX", "$-1"),
            ("EXISTS a", ":0"),
            ("SET a 1 NX", "+OK"),
            ("SET a 2 nx", "$-1"),
            ("GET a", "$1\r\n1"),
            ("SET a 3 xx", "+OK"),
            ("GET a", "$1\r\n3"),
            ("SET a 4 NX NX", "$-1"),
            ("SET a 4 NX XX", "-ERR syntax error"),
            ("SET a 4 BOGUS", "-ERR syntax error"),
            ("GET a", "$1\r\n3"),
        ]);
    }

    #[test]
    fn set_with_expiry_is_refused_and_stores_nothing() {
        let error = "-ERR SET options EX and PX are not supported yet";
        check(&[
            ("SET a 1 EX 10", error),
            ("SET a 1 px 10", error),
            ("SET a 1 NX EX 10", error),
            ("SET a 1 EX", error),
            ("EXISTS a", ":0"),
        ]);
    }

    #[test]
    fn del_and_exists() {
        check(&[
            ("MSET a 1 b 2 c 3", "+OK"),
            ("EXISTS a b x", ":2"),
            ("EXISTS a a", ":2"),
            ("DEL a a x b", ":2"),
            ("EXISTS a b c", ":1"),
            ("DEL a", ":0"),
        ]);
    }

    #[test]
    fn incr_and_decr() {
        check(&[
            ("INCR n", ":1"),
            ("INCR n", ":2"),
            ("GET n", "$1\r\n2"),
            ("DECR n", ":1"),
            ("DECR m", ":-1"),
            ("GET m", "$2\r\n-1"),
        ]);
    }

    #[test]
    fn incr_on_values_that_are_not_numbers() {
        for value in ["abc", "", "1.5", "01", "+1", "-0", "9223372036854775808"] {
            let mut db = Db::default();
            run(&mut db, &format!("SET n {value}"));
            for command in ["INCR n", "DECR n"] {
                assert_eq!(run(&mut db, command), format!("{NOT_INT}\r\n"), "{value:?}");
            }
            assert_eq!(
                run(&mut db, "GET n"),
                format!("${}\r\n{value}\r\n", value.len())
            );
        }
        let mut db = Db::default();
        run_bytes(&mut db, &[b"SET", b"n", b" 1"]);
        assert_eq!(run(&mut db, "INCR n"), format!("{NOT_INT}\r\n"));
    }

    #[test]
    fn incr_and_decr_overflow() {
        check(&[
            ("SET n 9223372036854775806", "+OK"),
            ("INCR n", ":9223372036854775807"),
            ("INCR n", OVERFLOW),
            ("GET n", "$19\r\n9223372036854775807"),
            ("SET n -9223372036854775807", "+OK"),
            ("DECR n", ":-9223372036854775808"),
            ("DECR n", OVERFLOW),
            ("GET n", "$20\r\n-9223372036854775808"),
        ]);
    }

    #[test]
    fn mset_and_mget() {
        check(&[
            ("MSET a 1 b 2 a 3", "+OK"),
            ("MGET a x b", "*3\r\n$1\r\n3\r\n$-1\r\n$1\r\n2"),
            (
                "MSET c 1 d",
                "-ERR wrong number of arguments for 'mset' command",
            ),
            ("EXISTS c", ":0"),
        ]);
    }

    #[test]
    fn mget_reply_is_limited() {
        let mut db = Db::default();
        let big = vec![b'v'; MAX_REPLY_LEN / 4];
        run_bytes(&mut db, &[b"SET", b"big", &big]);
        assert!(run(&mut db, "MGET big big big").starts_with("*3\r\n$16777216\r\nvvv"));
        assert_eq!(
            run(&mut db, "MGET big big big big"),
            "-ERR MGET reply would be larger than 64 MiB\r\n"
        );
    }

    #[test]
    fn dbsize_and_flushdb() {
        check(&[
            ("DBSIZE", ":0"),
            ("MSET a 1 b 2", "+OK"),
            ("DBSIZE", ":2"),
            ("FLUSHDB bogus", "-ERR syntax error"),
            ("FLUSHDB SYNC ASYNC", "-ERR syntax error"),
            ("DBSIZE", ":2"),
            ("FLUSHDB", "+OK"),
            ("DBSIZE", ":0"),
            ("SET a 1", "+OK"),
            ("FLUSHDB async", "+OK"),
            ("GET a", "$-1"),
            ("FLUSHDB sync", "+OK"),
        ]);
    }

    #[test]
    fn wrong_argument_counts() {
        for line in [
            "PING a b",
            "ECHO",
            "ECHO a b",
            "GET",
            "GET a b",
            "SET",
            "SET a",
            "DEL",
            "EXISTS",
            "INCR",
            "INCR a b",
            "DECR",
            "DECR a b",
            "MGET",
            "MSET",
            "MSET a",
            "MSET a 1 b",
            "DBSIZE a",
        ] {
            let name = line.split(' ').next().unwrap().to_lowercase();
            let want = format!("-ERR wrong number of arguments for '{name}' command");
            check(&[(line, &want), ("DBSIZE", ":0")]);
        }
    }

    #[test]
    fn unknown_commands() {
        let start = "-ERR unknown command";
        check(&[
            ("NOPE", &format!("{start} 'NOPE'")),
            (
                "nope a b",
                &format!("{start} 'nope', with args beginning with: 'a' 'b' "),
            ),
        ]);
        let mut db = Db::default();
        let long = "x".repeat(10_000);
        assert!(run(&mut db, &format!("{long} {long} {long}")).len() < 400);
    }
}
