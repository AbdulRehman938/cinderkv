//! One client's conversation, without the socket: bytes go in, replies come
//! out. The network code only has to move bytes.

use crate::cmd::{self, Db};
use crate::resp::{self, Parsed, Parser};

/// After a large command, an input buffer above this size is given back.
const KEEP_CAPACITY: usize = 64 * 1024;

#[derive(Debug, Default)]
pub struct Session {
    input: Vec<u8>,
    /// Input before this position belongs to commands that already ran.
    start: usize,
    parser: Parser,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// One command ran. There may be another one waiting.
    Ran,
    /// Nothing complete is waiting: `feed` more bytes.
    NeedInput,
    /// The input was broken. Send the output, then close the connection.
    Close,
}

impl Session {
    /// Adds bytes from the client. Call `step` until it returns `NeedInput`
    /// before feeding more; that is what keeps the buffer within
    /// `resp::MAX_COMMAND_LEN` plus the size of one read.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.input.extend_from_slice(bytes);
    }

    /// Runs at most one command and appends its reply to `out`. One at a time,
    /// so the caller can send replies before `out` grows large.
    pub fn step(&mut self, db: &mut Db, out: &mut Vec<u8>) -> Step {
        match self.parser.parse(&self.input[self.start..]) {
            Parsed::Complete { args, used } => {
                if !args.is_empty() {
                    cmd::execute(db, &args, out);
                }
                self.start += used;
                Step::Ran
            }
            Parsed::Incomplete => {
                self.discard_used_input();
                Step::NeedInput
            }
            Parsed::Invalid(error) => {
                resp::write_error(out, &error.message());
                Step::Close
            }
        }
    }

    /// Done once per batch, not once per command: it moves the leftover bytes
    /// to the front, which would be slow with thousands of small commands.
    fn discard_used_input(&mut self) {
        self.input.drain(..self.start);
        self.start = 0;
        if self.input.is_empty() && self.input.capacity() > KEEP_CAPACITY {
            self.input = Vec::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_buffer_is_given_back() {
        let (mut session, mut db, mut out) = (Session::default(), Db::default(), Vec::new());
        let value = vec![b'v'; 1024 * 1024];
        session.feed(format!("*2\r\n$4\r\nECHO\r\n${}\r\n", value.len()).as_bytes());
        session.feed(&value);
        session.feed(b"\r\n");
        assert_eq!(session.step(&mut db, &mut out), Step::Ran);
        assert_eq!(session.step(&mut db, &mut out), Step::NeedInput);
        assert_eq!(session.input.capacity(), 0);
    }
}
