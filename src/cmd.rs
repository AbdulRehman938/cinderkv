//! The commands and the data they work on. Nothing here knows about sockets.

use crate::conn;
pub use crate::db::Db;
use crate::expiry::{self, NOT_INT, moment, write_invalid_time};
use crate::resp;

/// Largest `MGET` reply: 64 MiB. Without a limit, a tiny request that names one
/// big key a million times would make the server build a reply of many
/// terabytes in memory.
pub const MAX_REPLY_LEN: usize = 64 * 1024 * 1024;

/// What the server remembers about one connection.
#[derive(Debug, Default)]
pub struct Client {
    pub id: u64,
    /// True after `HELLO 3`: null, map and text replies then use RESP3.
    pub resp3: bool,
    /// Set with `CLIENT SETNAME`. Empty means no name.
    pub name: Vec<u8>,
    /// Set by `QUIT`: close the connection once the replies are sent.
    pub quit: bool,
}

/// Everything a command may use: the data, the client that sent it, and the
/// place where its reply goes.
pub struct Ctx<'a> {
    pub db: &'a mut Db,
    pub client: &'a mut Client,
    pub out: &'a mut Vec<u8>,
}

impl Ctx<'_> {
    /// Writes "no such value" in the protocol the client chose.
    pub(crate) fn write_null(&mut self) {
        if self.client.resp3 {
            resp::write_null_resp3(self.out);
        } else {
            resp::write_null(self.out);
        }
    }
}

/// The arguments of one command. `args[0]` is the command name.
pub(crate) type Args<'a> = &'a [&'a [u8]];

struct Command {
    name: &'static str,
    /// Changes data, so it is refused when the log file does not work.
    write: bool,
    /// Allowed number of arguments, including the name.
    min_args: usize,
    max_args: usize,
    run: fn(&mut Ctx, Args),
}

const ANY: usize = usize::MAX;

#[rustfmt::skip]
const COMMANDS: &[Command] = &[
    Command { name: "get",     write: false, min_args: 2, max_args: 2,   run: get },
    Command { name: "set",     write: true,  min_args: 3, max_args: ANY, run: set },
    Command { name: "del",     write: true,  min_args: 2, max_args: ANY, run: del },
    Command { name: "exists",  write: false, min_args: 2, max_args: ANY, run: exists },
    Command { name: "incr",    write: true,  min_args: 2, max_args: 2,   run: incr },
    Command { name: "decr",    write: true,  min_args: 2, max_args: 2,   run: decr },
    Command { name: "mget",    write: false, min_args: 2, max_args: ANY, run: mget },
    Command { name: "mset",    write: true,  min_args: 3, max_args: ANY, run: mset },
    Command { name: "expire",  write: true,  min_args: 3, max_args: ANY, run: expiry::expire },
    Command { name: "pexpire", write: true,  min_args: 3, max_args: ANY, run: expiry::pexpire },
    Command { name: "ttl",     write: false, min_args: 2, max_args: 2,   run: expiry::ttl },
    Command { name: "pttl",    write: false, min_args: 2, max_args: 2,   run: expiry::pttl },
    Command { name: "persist", write: true,  min_args: 2, max_args: 2,   run: expiry::persist },
    Command { name: "ping",    write: false, min_args: 1, max_args: 2,   run: ping },
    Command { name: "echo",    write: false, min_args: 2, max_args: 2,   run: echo },
    Command { name: "dbsize",  write: false, min_args: 1, max_args: 1,   run: dbsize },
    Command { name: "flushdb", write: true,  min_args: 1, max_args: ANY, run: flushdb },
    Command { name: "hello",   write: false, min_args: 1, max_args: ANY, run: conn::hello },
    Command { name: "client",  write: false, min_args: 2, max_args: ANY, run: conn::client },
    Command { name: "info",    write: false, min_args: 1, max_args: ANY, run: conn::info },
    Command { name: "select",  write: false, min_args: 2, max_args: 2,   run: conn::select },
    Command { name: "auth",    write: false, min_args: 2, max_args: 3,   run: conn::auth },
    Command { name: "quit",    write: false, min_args: 1, max_args: ANY, run: conn::quit },
];

/// Runs one command and appends exactly one reply to `ctx.out`.
/// `args` must not be empty.
pub fn execute(ctx: &mut Ctx, args: Args) {
    let name = args[0];
    let found = COMMANDS
        .iter()
        .find(|c| c.name.as_bytes().eq_ignore_ascii_case(name));
    match found {
        None => unknown_command(args, ctx.out),
        Some(c) if args.len() < c.min_args || args.len() > c.max_args => {
            wrong_arg_count(c.name, ctx.out);
        }
        Some(c) => {
            if c.write
                && let Some(reason) = ctx.db.log_failure()
            {
                let message = format!(
                    "ERR writes are refused because the log file failed ({reason}). \
                     Solve the problem, then restart the server"
                );
                resp::write_error(ctx.out, message.as_bytes());
                return;
            }
            (c.run)(ctx, args);
            ctx.db.end_command(c.write);
        }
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

pub(crate) fn wrong_arg_count(name: &str, out: &mut Vec<u8>) {
    let message = format!("ERR wrong number of arguments for '{name}' command");
    resp::write_error(out, message.as_bytes());
}

fn ping(ctx: &mut Ctx, args: Args) {
    match args.get(1) {
        Some(message) => resp::write_bulk(ctx.out, message),
        None => resp::write_simple(ctx.out, "PONG"),
    }
}

fn echo(ctx: &mut Ctx, args: Args) {
    resp::write_bulk(ctx.out, args[1]);
}

fn get(ctx: &mut Ctx, args: Args) {
    match ctx.db.get(args[1]) {
        Some(value) => resp::write_bulk(ctx.out, value),
        None => ctx.write_null(),
    }
}

/// `SET key value [NX | XX] [EX seconds | PX milliseconds]`. NX: only if the key
/// is new. XX: only if it exists. Without EX or PX, an old expiry is cleared.
fn set(ctx: &mut Ctx, args: Args) {
    let (mut nx, mut xx) = (false, false);
    let mut expiry: Option<(&[u8], i64)> = None; // amount and unit in ms
    let mut options = args[3..].iter();
    while let Some(option) = options.next() {
        let is = |name: &[u8]| option.eq_ignore_ascii_case(name);
        let unit = if is(b"EX") { 1000 } else { 1 };
        if is(b"NX") {
            nx = true;
        } else if is(b"XX") {
            xx = true;
        } else if (is(b"EX") || is(b"PX"))
            && expiry.is_none_or(|(_, other)| other == unit)
            && let Some(amount) = options.next()
        {
            expiry = Some((amount, unit));
        } else {
            resp::write_error(ctx.out, b"ERR syntax error");
            return;
        }
    }
    if nx && xx {
        resp::write_error(ctx.out, b"ERR syntax error");
        return;
    }

    let mut expires = None;
    if let Some((amount, unit)) = expiry {
        let Some(amount) = resp::parse_int(amount) else {
            resp::write_error(ctx.out, NOT_INT);
            return;
        };
        match moment(ctx.db.now(), amount, unit) {
            Some(at) if amount > 0 => expires = Some(at as u64),
            _ => {
                write_invalid_time("set", ctx.out);
                return;
            }
        }
    }

    if nx || xx {
        let exists = ctx.db.contains(args[1]);
        if (nx && exists) || (xx && !exists) {
            ctx.write_null();
            return;
        }
    }
    ctx.db.put(args[1], args[2], expires);
    resp::write_simple(ctx.out, "OK");
}

fn del(ctx: &mut Ctx, args: Args) {
    // An expired key is removed as well, but does not count.
    let removed = args[1..]
        .iter()
        .filter(|&&key| ctx.db.contains(key) && ctx.db.delete(key))
        .count();
    resp::write_int(ctx.out, removed as i64);
}

/// A key that is named twice counts twice, as in Redis.
fn exists(ctx: &mut Ctx, args: Args) {
    let found = args[1..]
        .iter()
        .filter(|&&key| ctx.db.contains(key))
        .count();
    resp::write_int(ctx.out, found as i64);
}

fn incr(ctx: &mut Ctx, args: Args) {
    add(ctx, args[1], 1);
}

fn decr(ctx: &mut Ctx, args: Args) {
    add(ctx, args[1], -1);
}

/// A missing key counts as 0. An expiry time is kept. On any error the stored value stays as it was.
fn add(ctx: &mut Ctx, key: &[u8], amount: i64) {
    let (current, expires) = match ctx.db.entry(key) {
        Some((value, expires)) => (resp::parse_int(value), expires),
        None => (Some(0), None),
    };
    let Some(current) = current else {
        resp::write_error(ctx.out, NOT_INT);
        return;
    };
    let Some(sum) = current.checked_add(amount) else {
        resp::write_error(ctx.out, b"ERR increment or decrement would overflow");
        return;
    };
    ctx.db.put(key, sum.to_string().as_bytes(), expires);
    resp::write_int(ctx.out, sum);
}

fn mget(ctx: &mut Ctx, args: Args) {
    // 32 is more than the bytes around each value: "$<length>\r\n" and "\r\n".
    let size: usize = args[1..]
        .iter()
        .map(|&key| 32 + ctx.db.get(key).map_or(0, <[u8]>::len))
        .sum();
    if size > MAX_REPLY_LEN {
        resp::write_error(ctx.out, b"ERR MGET reply would be larger than 64 MiB");
        return;
    }
    resp::write_array(ctx.out, args.len() - 1);
    for &key in &args[1..] {
        match ctx.db.get(key) {
            Some(value) => resp::write_bulk(ctx.out, value),
            None => ctx.write_null(),
        }
    }
}

fn mset(ctx: &mut Ctx, args: Args) {
    let (pairs, rest) = args[1..].as_chunks::<2>();
    if !rest.is_empty() {
        wrong_arg_count("mset", ctx.out);
        return;
    }
    for [key, value] in pairs {
        ctx.db.put(key, value, None);
    }
    resp::write_simple(ctx.out, "OK");
}

fn dbsize(ctx: &mut Ctx, _: Args) {
    resp::write_int(ctx.out, ctx.db.len() as i64);
}

/// `FLUSHDB [ASYNC | SYNC]`. Both do the same here: with one thread there is
/// nothing to do in the background.
fn flushdb(ctx: &mut Ctx, args: Args) {
    let ok = match args[1..] {
        [] => true,
        [mode] => mode.eq_ignore_ascii_case(b"ASYNC") || mode.eq_ignore_ascii_case(b"SYNC"),
        _ => false,
    };
    if !ok {
        resp::write_error(ctx.out, b"ERR syntax error");
        return;
    }
    ctx.db.clear();
    resp::write_simple(ctx.out, "OK");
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
        let mut client = Client::default();
        execute(
            &mut Ctx {
                db,
                client: &mut client,
                out: &mut out,
            },
            args,
        );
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
    fn set_with_a_bad_expiry_stores_nothing() {
        let invalid = "-ERR invalid expire time in 'set' command";
        check(&[
            ("SET a 1 EX", "-ERR syntax error"),
            ("SET a 1 EX 10 PX 10", "-ERR syntax error"),
            ("SET a 1 EX ten", NOT_INT),
            ("SET a 1 EX 0", invalid),
            ("SET a 1 px -5", invalid),
            ("SET a 1 EX 9223372036854775807", invalid),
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
