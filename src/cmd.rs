//! The commands and the data they work on. Nothing here knows about sockets.

use crate::conn;
use crate::resp;
use crate::table::Table;

/// Largest `MGET` reply: 64 MiB. Without a limit, a tiny request that names one
/// big key a million times would make the server build a reply of many
/// terabytes in memory.
pub const MAX_REPLY_LEN: usize = 64 * 1024 * 1024;

/// All keys and values. Both are plain bytes, so any data is allowed.
#[derive(Default)]
pub struct Db {
    pub(crate) map: Table,
}

impl Db {
    /// Does a small part of the housekeeping that commands left behind.
    /// `effort` limits it. Returns true if there is more to do.
    pub fn tidy(&mut self, effort: usize) -> bool {
        self.map.tidy(effort)
    }
}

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
    /// Allowed number of arguments, including the name.
    min_args: usize,
    max_args: usize,
    run: fn(&mut Ctx, Args),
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
    Command { name: "hello",   min_args: 1, max_args: ANY, run: conn::hello },
    Command { name: "client",  min_args: 2, max_args: ANY, run: conn::client },
    Command { name: "info",    min_args: 1, max_args: ANY, run: conn::info },
    Command { name: "select",  min_args: 2, max_args: 2,   run: conn::select },
    Command { name: "auth",    min_args: 2, max_args: 3,   run: conn::auth },
    Command { name: "quit",    min_args: 1, max_args: ANY, run: conn::quit },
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
        Some(c) => (c.run)(ctx, args),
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
    match ctx.db.map.get(args[1]) {
        Some(value) => resp::write_bulk(ctx.out, value),
        None => ctx.write_null(),
    }
}

/// `SET key value [NX | XX]`. NX: only if the key is new. XX: only if it exists.
fn set(ctx: &mut Ctx, args: Args) {
    let (mut nx, mut xx) = (false, false);
    for option in &args[3..] {
        if option.eq_ignore_ascii_case(b"NX") {
            nx = true;
        } else if option.eq_ignore_ascii_case(b"XX") {
            xx = true;
        } else if option.eq_ignore_ascii_case(b"EX") || option.eq_ignore_ascii_case(b"PX") {
            // Phase 5 adds expiry. Ignoring the option would keep a key forever
            // that the client expects to disappear.
            resp::write_error(ctx.out, b"ERR SET options EX and PX are not supported yet");
            return;
        } else {
            resp::write_error(ctx.out, b"ERR syntax error");
            return;
        }
    }
    if nx && xx {
        resp::write_error(ctx.out, b"ERR syntax error");
        return;
    }

    let exists = ctx.db.map.contains_key(args[1]);
    if (nx && exists) || (xx && !exists) {
        ctx.write_null();
        return;
    }
    ctx.db.map.insert(args[1], args[2]);
    resp::write_simple(ctx.out, "OK");
}

fn del(ctx: &mut Ctx, args: Args) {
    let removed = args[1..]
        .iter()
        .filter(|&&key| ctx.db.map.remove(key))
        .count();
    resp::write_int(ctx.out, removed as i64);
}

/// A key that is named twice counts twice, as in Redis.
fn exists(ctx: &mut Ctx, args: Args) {
    let found = args[1..]
        .iter()
        .filter(|&&key| ctx.db.map.contains_key(key))
        .count();
    resp::write_int(ctx.out, found as i64);
}

fn incr(ctx: &mut Ctx, args: Args) {
    add(ctx, args[1], 1);
}

fn decr(ctx: &mut Ctx, args: Args) {
    add(ctx, args[1], -1);
}

/// A missing key counts as 0. On any error the stored value stays as it was.
fn add(ctx: &mut Ctx, key: &[u8], amount: i64) {
    let current = match ctx.db.map.get(key) {
        Some(value) => resp::parse_int(value),
        None => Some(0),
    };
    let Some(current) = current else {
        resp::write_error(ctx.out, b"ERR value is not an integer or out of range");
        return;
    };
    let Some(sum) = current.checked_add(amount) else {
        resp::write_error(ctx.out, b"ERR increment or decrement would overflow");
        return;
    };
    ctx.db.map.insert(key, sum.to_string().as_bytes());
    resp::write_int(ctx.out, sum);
}

fn mget(ctx: &mut Ctx, args: Args) {
    // 32 is more than the bytes around each value: "$<length>\r\n" and "\r\n".
    let size: usize = args[1..]
        .iter()
        .map(|&key| 32 + ctx.db.map.get(key).map_or(0, <[u8]>::len))
        .sum();
    if size > MAX_REPLY_LEN {
        resp::write_error(ctx.out, b"ERR MGET reply would be larger than 64 MiB");
        return;
    }
    resp::write_array(ctx.out, args.len() - 1);
    for &key in &args[1..] {
        match ctx.db.map.get(key) {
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
        ctx.db.map.insert(key, value);
    }
    resp::write_simple(ctx.out, "OK");
}

fn dbsize(ctx: &mut Ctx, _: Args) {
    resp::write_int(ctx.out, ctx.db.map.len() as i64);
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
    ctx.db.map.clear();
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
