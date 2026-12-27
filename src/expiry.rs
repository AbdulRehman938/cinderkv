//! The commands that read and change expiry times.

use crate::cmd::{Args, Ctx};
use crate::resp;

pub(crate) const NOT_INT: &[u8] = b"ERR value is not an integer or out of range";

/// The moment that lies `amount` units after `now`, in milliseconds. It can be
/// in the past. `None` if it is too large to be a time.
pub(crate) fn moment(now: u64, amount: i64, unit_ms: i64) -> Option<i64> {
    amount.checked_mul(unit_ms)?.checked_add(now as i64)
}

pub(crate) fn write_invalid_time(command: &str, out: &mut Vec<u8>) {
    let message = format!("ERR invalid expire time in '{command}' command");
    resp::write_error(out, message.as_bytes());
}

/// `EXPIRE key seconds [NX]`. NX: only if the key has no expiry time yet.
pub fn expire(ctx: &mut Ctx, args: Args) {
    expire_after(ctx, args, "expire", 1000);
}

/// `PEXPIRE key milliseconds [NX]`
pub fn pexpire(ctx: &mut Ctx, args: Args) {
    expire_after(ctx, args, "pexpire", 1);
}

fn expire_after(ctx: &mut Ctx, args: Args, command: &str, unit_ms: i64) {
    let mut nx = false;
    for option in &args[3..] {
        if !option.eq_ignore_ascii_case(b"NX") {
            // At most 128 bytes of it, so that an error never becomes huge.
            let shown = &option[..option.len().min(128)];
            resp::write_error(ctx.out, &[b"ERR Unsupported option ", shown].concat());
            return;
        }
        nx = true;
    }
    let Some(amount) = resp::parse_int(args[2]) else {
        resp::write_error(ctx.out, NOT_INT);
        return;
    };
    let Some(at) = moment(ctx.db.now(), amount, unit_ms) else {
        write_invalid_time(command, ctx.out);
        return;
    };

    let key = args[1];
    let done = match ctx.db.expiry(key) {
        None => false,
        Some(Some(_)) if nx => false,
        // A time that has passed already removes the key at once.
        Some(_) if at <= ctx.db.now() as i64 => ctx.db.delete(key),
        Some(_) => {
            ctx.db.set_expiry(key, Some(at as u64));
            true
        }
    };
    resp::write_int(ctx.out, i64::from(done));
}

/// Seconds left, rounded. -1: the key never expires. -2: there is no such key.
pub fn ttl(ctx: &mut Ctx, args: Args) {
    let left = time_left(ctx, args[1]);
    resp::write_int(ctx.out, if left < 0 { left } else { (left + 500) / 1000 });
}

/// Like `TTL`, but in milliseconds.
pub fn pttl(ctx: &mut Ctx, args: Args) {
    let left = time_left(ctx, args[1]);
    resp::write_int(ctx.out, left);
}

fn time_left(ctx: &mut Ctx, key: &[u8]) -> i64 {
    match ctx.db.expiry(key) {
        None => -2,
        Some(None) => -1,
        Some(Some(at)) => (at - ctx.db.now()) as i64,
    }
}

/// Removes the expiry time. Replies 1 if there was one.
pub fn persist(ctx: &mut Ctx, args: Args) {
    let had_one = matches!(ctx.db.expiry(args[1]), Some(Some(_)));
    if had_one {
        ctx.db.set_expiry(args[1], None);
    }
    resp::write_int(ctx.out, i64::from(had_one));
}

#[cfg(test)]
mod tests {
    use crate::cmd::{Client, Ctx, Db, execute};

    /// Runs one command, written as words.
    fn run(db: &mut Db, line: &str) -> String {
        let args: Vec<&[u8]> = line.split(' ').map(str::as_bytes).collect();
        let (mut client, mut out) = (Client::default(), Vec::new());
        execute(
            &mut Ctx {
                db,
                client: &mut client,
                out: &mut out,
            },
            &args,
        );
        String::from_utf8(out).unwrap()
    }

    /// Runs steps of (time in ms, command, reply) with a fake clock.
    fn check(steps: &[(u64, &str, &str)]) {
        let mut db = Db::default();
        for (time, line, want) in steps {
            db.set_time(1_000_000 + time);
            assert_eq!(run(&mut db, line), format!("{want}\r\n"), "{time}: {line}");
        }
    }

    #[test]
    fn a_key_disappears_exactly_on_time() {
        for (set, expire) in [
            ("SET a 1 PX 5000", "PING"),
            ("SET a 1 ex 5", "PING"),
            ("SET a 1", "EXPIRE a 5"),
            ("SET a 1", "PEXPIRE a 5000 nx"),
        ] {
            let mut db = Db::default();
            run(&mut db, set);
            run(&mut db, expire);
            db.set_time(4999);
            assert_eq!(run(&mut db, "GET a"), "$1\r\n1\r\n");
            assert_eq!(run(&mut db, "PTTL a"), ":1\r\n");
            db.set_time(5000);
            assert_eq!(run(&mut db, "DBSIZE"), ":1\r\n");
            assert_eq!(run(&mut db, "GET a"), "$-1\r\n");
            assert_eq!(run(&mut db, "DBSIZE"), ":0\r\n");
        }
    }

    /// Whatever command touches an expired key first must treat it as missing.
    #[test]
    fn every_command_treats_an_expired_key_as_missing() {
        for (line, want) in [
            ("GET a", "$-1"),
            ("MGET a", "*1\r\n$-1"),
            ("EXISTS a", ":0"),
            ("DEL a", ":0"),
            ("TTL a", ":-2"),
            ("PTTL a", ":-2"),
            ("PERSIST a", ":0"),
            ("EXPIRE a 10", ":0"),
            ("INCR a", ":1"),
            ("SET a 2 XX", "$-1"),
            ("SET a 2 NX", "+OK"),
        ] {
            check(&[(0, "SET a 7 PX 100", "+OK"), (100, line, want)]);
        }
    }

    #[test]
    fn what_keeps_and_what_clears_an_expiry() {
        check(&[
            (0, "SET a 1 EX 100", "+OK"),
            (0, "INCR a", ":2"),
            (0, "DECR a", ":1"),
            (1000, "TTL a", ":99"),
            (1000, "SET a 100000000000", "+OK"),
            (1000, "TTL a", ":-1"),
            (1000, "EXPIRE a 10", ":1"),
            (1000, "INCR a", ":100000000001"),
            (1000, "TTL a", ":10"),
            (1000, "MSET a 5", "+OK"),
            (1000, "TTL a", ":-1"),
            (1000, "SET a 5 PX 700 XX", "+OK"),
            (1000, "SET a 6 NX", "$-1"), // a refused SET changes nothing
            (1000, "PTTL a", ":700"),
            (1000, "PERSIST a", ":1"),
            (1000, "PERSIST a", ":0"),
            (9000, "GET a", "$1\r\n5"),
        ]);
    }

    #[test]
    fn expire_with_nx_and_with_a_time_in_the_past() {
        check(&[
            (0, "EXPIRE a 10", ":0"),
            (0, "SET a 1", "+OK"),
            (0, "EXPIRE a 10 NX", ":1"),
            (0, "EXPIRE a 99 NX", ":0"),
            (0, "EXPIRE a -1 NX", ":0"),
            (0, "TTL a", ":10"),
            (0, "EXPIRE a 20", ":1"),
            (0, "TTL a", ":20"),
            (0, "EXPIRE a 0", ":1"),
            (0, "EXISTS a", ":0"),
        ]);
    }

    /// 100,000 keys expire at the same moment. Every step stays small, and
    /// keys that are not due stay.
    #[test]
    fn many_keys_expiring_together_are_removed_in_small_steps() {
        let mut db = Db::default();
        for n in 0..100_000 {
            run(&mut db, &format!("SET temp:{n} x PX 60000"));
            if n % 10 == 0 {
                run(&mut db, &format!("SET later:{n} x PX 900000"));
                run(&mut db, &format!("SET keep:{n} x"));
            }
        }
        while db.tidy(128).is_some_and(|wait| wait.as_millis() == 1) {}
        assert_eq!((db.len(), db.expiring()), (120_000, 110_000));

        db.set_time(60_000);
        while db.expiring() > 10_000 {
            let before = db.len();
            assert!(db.tidy(128).is_some());
            assert!(before - db.len() <= 128);
        }
        assert_eq!(db.len(), 20_000);
        assert_eq!(run(&mut db, "PTTL later:0"), ":840000\r\n");

        // Then it rests until the next key is due.
        while db.tidy(128).unwrap().as_millis() == 1 {}
        assert_eq!(db.tidy(128).unwrap().as_millis(), 10_000);
        db.set_time(900_000);
        while db.tidy(128).is_some() {}
        assert_eq!((db.len(), db.expiring()), (10_000, 0));
    }
}
