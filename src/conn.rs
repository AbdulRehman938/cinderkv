//! Commands about the connection itself: what clients send when they connect.
//!
//! The set was chosen by recording what node-redis 6.4.0 and ioredis 6.2.0
//! really send. The replies follow Redis 8.12.2, except where noted.

use crate::DISPLAY_NAME;
use crate::cmd::{Args, Ctx, wrong_arg_count};
use crate::resp;

const NO_PASSWORD: &[u8] = b"ERR AUTH is not supported: this server has no password";
const BAD_NAME: &str = "cannot contain spaces, newlines or special characters.";

/// `HELLO [2 | 3 [SETNAME name]]`: chooses the protocol and describes the
/// server. On an error nothing changes.
pub fn hello(ctx: &mut Ctx, args: Args) {
    let mut resp3 = ctx.client.resp3;
    if let Some(version) = args.get(1) {
        resp3 = match resp::parse_int(version) {
            Some(2) => false,
            Some(3) => true,
            Some(_) => {
                resp::write_error(ctx.out, b"NOPROTO unsupported protocol version");
                return;
            }
            None => {
                let message = b"ERR Protocol version is not an integer or out of range";
                resp::write_error(ctx.out, message);
                return;
            }
        };
    }

    let mut name = None;
    let mut options = args.iter().skip(2);
    while let Some(option) = options.next() {
        if option.eq_ignore_ascii_case(b"AUTH") && options.len() >= 2 {
            resp::write_error(ctx.out, NO_PASSWORD);
            return;
        }
        match options.next() {
            Some(value) if option.eq_ignore_ascii_case(b"SETNAME") => {
                if !is_plain_text(value) {
                    resp::write_error(ctx.out, format!("ERR Client names {BAD_NAME}").as_bytes());
                    return;
                }
                name = Some(value.to_vec());
            }
            _ => {
                let message = [b"ERR Syntax error in HELLO option '", *option, b"'"].concat();
                resp::write_error(ctx.out, &message);
                return;
            }
        }
    }

    ctx.client.resp3 = resp3;
    if let Some(name) = name {
        ctx.client.name = name;
    }

    // RESP2 has no maps, so it gets a plain list of keys and values.
    const PAIRS: usize = 7;
    if resp3 {
        resp::write_map_resp3(ctx.out, PAIRS);
    } else {
        resp::write_array(ctx.out, PAIRS * 2);
    }
    let out = &mut *ctx.out;
    write_text_pair(out, "server", DISPLAY_NAME);
    write_text_pair(out, "version", env!("CARGO_PKG_VERSION"));
    resp::write_bulk(out, b"proto");
    resp::write_int(out, if resp3 { 3 } else { 2 });
    resp::write_bulk(out, b"id");
    resp::write_int(out, ctx.client.id as i64);
    write_text_pair(out, "mode", "standalone");
    write_text_pair(out, "role", "master");
    resp::write_bulk(out, b"modules");
    resp::write_array(out, 0);
}

fn write_text_pair(out: &mut Vec<u8>, key: &str, value: &str) {
    resp::write_bulk(out, key.as_bytes());
    resp::write_bulk(out, value.as_bytes());
}

/// `CLIENT ID | GETNAME | SETNAME name | SETINFO option value`
pub fn client(ctx: &mut Ctx, args: Args) {
    let subcommand = args[1].to_ascii_lowercase();
    let (name, arg_count) = match &subcommand[..] {
        b"id" => ("client|id", 2),
        b"getname" => ("client|getname", 2),
        b"setname" => ("client|setname", 3),
        b"setinfo" => ("client|setinfo", 4),
        _ => {
            // Cut the name, so that the error stays short.
            let shown = &args[1][..args[1].len().min(128)];
            let message = [b"ERR unknown subcommand '", shown, b"'. Try CLIENT HELP."].concat();
            resp::write_error(ctx.out, &message);
            return;
        }
    };
    if args.len() != arg_count {
        wrong_arg_count(name, ctx.out);
        return;
    }

    match &subcommand[..] {
        b"id" => resp::write_int(ctx.out, ctx.client.id as i64),
        b"getname" if ctx.client.name.is_empty() => ctx.write_null(),
        b"getname" => resp::write_bulk(ctx.out, &ctx.client.name),
        b"setname" if is_plain_text(args[2]) => {
            ctx.client.name = args[2].to_vec();
            resp::write_simple(ctx.out, "OK");
        }
        b"setname" => {
            resp::write_error(ctx.out, format!("ERR Client names {BAD_NAME}").as_bytes());
        }
        _ => set_info(ctx, args[2], args[3]),
    }
}

/// Clients report their library name and version. Nothing shows these yet, so
/// they are checked but not stored.
fn set_info(ctx: &mut Ctx, option: &[u8], value: &[u8]) {
    let known = [b"LIB-NAME", &b"LIB-VER"[..]];
    let Some(option) = known.iter().find(|k| k.eq_ignore_ascii_case(option)) else {
        let shown = &option[..option.len().min(128)];
        resp::write_error(
            ctx.out,
            &[b"ERR Unrecognized option '", shown, b"'"].concat(),
        );
        return;
    };
    if is_plain_text(value) {
        resp::write_simple(ctx.out, "OK");
    } else {
        let message = [b"ERR ", *option, b" ", BAD_NAME.as_bytes()].concat();
        resp::write_error(ctx.out, &message);
    }
}

/// Printable ASCII without spaces.
fn is_plain_text(text: &[u8]) -> bool {
    text.iter().all(u8::is_ascii_graphic)
}

/// `INFO [section ...]`. ioredis needs `loading:0` before it sends commands.
pub fn info(ctx: &mut Ctx, args: Args) {
    let keys = ctx.db.len();
    let keyspace = match keys {
        0 => String::new(),
        _ => format!(
            "db0:keys={keys},expires={},avg_ttl=0\r\n",
            ctx.db.expiring()
        ),
    };
    let server = format!(
        "server_name:{DISPLAY_NAME}\r\nserver_version:{}\r\nredis_mode:standalone\r\n\
         process_id:{}\r\n",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    );
    let sections = [
        ("Server", &server[..]),
        ("Persistence", "loading:0\r\n"),
        ("Replication", "role:master\r\n"),
        ("Keyspace", &keyspace),
    ];

    let wanted = |name: &str| {
        args.len() == 1
            || args[1..].iter().any(|&arg| {
                [name, "all", "default", "everything"]
                    .iter()
                    .any(|n| n.as_bytes().eq_ignore_ascii_case(arg))
            })
    };
    let text: Vec<String> = sections
        .iter()
        .filter(|(name, _)| wanted(name))
        .map(|(name, lines)| format!("# {name}\r\n{lines}"))
        .collect();
    let text = text.join("\r\n");
    if ctx.client.resp3 {
        resp::write_text_resp3(ctx.out, &text);
    } else {
        resp::write_bulk(ctx.out, text.as_bytes());
    }
}

/// There is one database. Redis has 16 by default.
pub fn select(ctx: &mut Ctx, args: Args) {
    match resp::parse_int(args[1]) {
        Some(0) => resp::write_simple(ctx.out, "OK"),
        Some(_) => resp::write_error(ctx.out, b"ERR DB index is out of range"),
        None => resp::write_error(ctx.out, b"ERR value is not an integer or out of range"),
    }
}

/// Always refused. Saying OK would let someone believe a password protects them.
pub fn auth(ctx: &mut Ctx, _: Args) {
    resp::write_error(ctx.out, NO_PASSWORD);
}

pub fn quit(ctx: &mut Ctx, _: Args) {
    ctx.client.quit = true;
    resp::write_simple(ctx.out, "OK");
}

#[cfg(test)]
mod tests {
    use crate::cmd::{Client, Ctx, Db, execute};

    /// Runs commands on one connection and checks each reply.
    fn check(steps: &[(&str, &str)]) -> Client {
        let (mut db, mut client) = (
            Db::default(),
            Client {
                id: 7,
                ..Client::default()
            },
        );
        for (line, want) in steps {
            let args: Vec<&[u8]> = line.split(' ').map(str::as_bytes).collect();
            let mut out = Vec::new();
            execute(
                &mut Ctx {
                    db: &mut db,
                    client: &mut client,
                    out: &mut out,
                },
                &args,
            );
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("{want}\r\n"),
                "{line}"
            );
        }
        client
    }

    fn hello_reply(start: &str, proto: u8) -> String {
        format!(
            "{start}\r\n$6\r\nserver\r\n$10\r\nredisNinja\r\n$7\r\nversion\r\n$5\r\n0.1.0\r\n\
             $5\r\nproto\r\n:{proto}\r\n$2\r\nid\r\n:7\r\n$4\r\nmode\r\n$10\r\nstandalone\r\n\
             $4\r\nrole\r\n$6\r\nmaster\r\n$7\r\nmodules\r\n*0"
        )
    }

    const AUTH: &str = "-ERR AUTH is not supported: this server has no password";
    const NAME: &str = "-ERR Client names cannot contain spaces, newlines or special characters.";

    #[test]
    fn hello_switches_the_protocol() {
        let (two, three) = (hello_reply("*14", 2), hello_reply("%7", 3));
        check(&[
            ("HELLO", &two),
            ("GET x", "$-1"),
            ("HELLO 3", &three),
            ("GET x", "_"),
            ("MGET x", "*1\r\n_"),
            ("SET x 1 XX", "_"),
            ("CLIENT GETNAME", "_"),
            ("INFO nosuch", "=4\r\ntxt:"),
            ("HELLO", &three),
            ("HELLO 2", &two),
            ("GET x", "$-1"),
        ]);
    }

    #[test]
    fn hello_errors_change_nothing() {
        check(&[
            ("HELLO 4", "-NOPROTO unsupported protocol version"),
            (
                "HELLO x",
                "-ERR Protocol version is not an integer or out of range",
            ),
            ("HELLO 3 AUTH default pw", AUTH),
            ("HELLO 3 SETNAME a AUTH default pw", AUTH),
            (
                "HELLO 3 AUTH default",
                "-ERR Syntax error in HELLO option 'AUTH'",
            ),
            (
                "HELLO 3 SETNAME",
                "-ERR Syntax error in HELLO option 'SETNAME'",
            ),
            (
                "HELLO 3 SETNAME a BOGUS",
                "-ERR Syntax error in HELLO option 'BOGUS'",
            ),
            ("HELLO 3 SETNAME a\n", NAME),
            ("GET x", "$-1"),
            ("CLIENT GETNAME", "$-1"),
            ("HELLO 3 SETNAME me", &hello_reply("%7", 3)),
            ("CLIENT GETNAME", "$2\r\nme"),
        ]);
    }

    #[test]
    fn client_subcommands() {
        check(&[
            ("CLIENT ID", ":7"),
            ("CLIENT GETNAME", "$-1"),
            ("CLIENT SETNAME me", "+OK"),
            ("client getname", "$2\r\nme"),
            ("CLIENT SETNAME a\tb", NAME),
            ("CLIENT SETNAME ", "+OK"),
            ("CLIENT GETNAME", "$-1"),
            ("CLIENT SETINFO LIB-NAME x", "+OK"),
            ("CLIENT SETINFO lib-ver 1", "+OK"),
            (
                "CLIENT SETINFO lib-ver \t",
                "-ERR LIB-VER cannot contain spaces, newlines or special characters.",
            ),
            ("CLIENT SETINFO FOO x", "-ERR Unrecognized option 'FOO'"),
            (
                "CLIENT",
                "-ERR wrong number of arguments for 'client' command",
            ),
            (
                "CLIENT ID a",
                "-ERR wrong number of arguments for 'client|id' command",
            ),
            (
                "CLIENT GETNAME a",
                "-ERR wrong number of arguments for 'client|getname' command",
            ),
            (
                "CLIENT SETNAME",
                "-ERR wrong number of arguments for 'client|setname' command",
            ),
            (
                "CLIENT SETINFO a",
                "-ERR wrong number of arguments for 'client|setinfo' command",
            ),
            (
                "CLIENT NOPE",
                "-ERR unknown subcommand 'NOPE'. Try CLIENT HELP.",
            ),
        ]);
    }

    #[test]
    fn select_auth_and_quit() {
        let client = check(&[
            ("SELECT 0", "+OK"),
            ("SELECT 1", "-ERR DB index is out of range"),
            ("SELECT -1", "-ERR DB index is out of range"),
            ("SELECT x", "-ERR value is not an integer or out of range"),
            (
                "SELECT",
                "-ERR wrong number of arguments for 'select' command",
            ),
            ("AUTH pw", AUTH),
            ("AUTH default pw", AUTH),
            ("AUTH", "-ERR wrong number of arguments for 'auth' command"),
        ]);
        assert!(!client.quit);
        assert!(check(&[("QUIT", "+OK")]).quit);
    }

    #[test]
    fn info_sections() {
        check(&[
            ("INFO keyspace", "$12\r\n# Keyspace\r\n"),
            ("SET a 1", "+OK"),
            (
                "INFO KEYSPACE",
                "$44\r\n# Keyspace\r\ndb0:keys=1,expires=0,avg_ttl=0\r\n",
            ),
            (
                "INFO persistence replication",
                "$56\r\n# Persistence\r\nloading:0\r\n\r\n# Replication\r\nrole:master\r\n",
            ),
            ("INFO nosuch", "$0\r\n"),
        ]);
    }
}
