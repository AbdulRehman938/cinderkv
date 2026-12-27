//! One client's conversation, without the socket: bytes go in, replies come
//! out. The network code only has to move bytes.

use crate::cmd::{self, Client, Ctx, Db};
use crate::resp::{self, Parsed, Parser};

/// A buffer keeps at most this much memory while it is (almost) empty. Small
/// enough that thousands of idle clients stay cheap.
const KEEP_CAPACITY: usize = 4 * 1024;

/// Gives memory back once a buffer holds far less than it could.
pub(crate) fn release_unused(buffer: &mut Vec<u8>) {
    if buffer.capacity() > KEEP_CAPACITY && buffer.len() < buffer.capacity() / 4 {
        // An empty buffer is freed completely.
        buffer.shrink_to(if buffer.is_empty() { 0 } else { KEEP_CAPACITY });
    }
}

#[derive(Debug, Default)]
pub struct Session {
    input: Vec<u8>,
    /// Input before this position belongs to commands that already ran.
    start: usize,
    parser: Parser,
    client: Client,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// One command ran. There may be another one waiting.
    Ran,
    /// Nothing complete is waiting: `feed` more bytes.
    NeedInput,
    /// The input was broken, or the client sent `QUIT`. Send the output, then
    /// close the connection.
    Close,
}

impl Session {
    pub fn new(client_id: u64) -> Self {
        Self {
            client: Client {
                id: client_id,
                ..Client::default()
            },
            ..Self::default()
        }
    }

    /// Bytes of memory held for input that is waiting.
    pub fn memory(&self) -> usize {
        self.input.capacity() + self.parser.memory()
    }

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
                    cmd::execute(
                        &mut Ctx {
                            db,
                            client: &mut self.client,
                            out,
                        },
                        &args,
                    );
                }
                self.start += used;
                if self.client.quit {
                    Step::Close
                } else {
                    Step::Ran
                }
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
        release_unused(&mut self.input);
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
