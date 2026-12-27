//! The RESP protocol: reading commands and writing replies.
//!
//! A command arrives as an array of byte strings. `GET name` looks like this:
//!
//! ```text
//! *2\r\n  $3\r\nGET\r\n  $4\r\nname\r\n
//! ```

use std::io::Write;
use std::ops::Range;

/// Most arguments in one command, including the command name.
pub const MAX_ARGS: usize = 1024 * 1024;
/// Largest single argument: 16 MiB.
pub const MAX_ARG_LEN: usize = 16 * 1024 * 1024;
/// Largest whole command, as sent over the network: 32 MiB. This also limits
/// how much unprocessed input a connection can make the server keep.
pub const MAX_COMMAND_LEN: usize = 32 * 1024 * 1024;
/// Longest `*<count>` or `$<length>` line, including `\r\n`.
pub const MAX_HEADER_LEN: usize = 32;

/// What the parser found at the start of the input.
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed<'a> {
    /// A whole command. `used` is how many input bytes it took. `args` can be
    /// empty, because `*0\r\n` is legal; such a command gets no reply.
    Complete { args: Vec<&'a [u8]>, used: usize },
    /// Fine so far, but more bytes are needed.
    Incomplete,
    /// Broken input. There is no way to find the next command after this, so
    /// the connection must be closed.
    Invalid(ProtocolError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    /// The argument count is not a number, or is above `MAX_ARGS`.
    BadCount,
    /// The argument length is not a number, is negative, or is above `MAX_ARG_LEN`.
    BadLength,
    /// The command would be longer than `MAX_COMMAND_LEN`.
    CommandTooLong,
    /// A `*` or `$` was expected.
    Expected { marker: u8, got: u8 },
    /// The bytes after an argument were not `\r\n`.
    MissingLineEnd,
}

impl ProtocolError {
    /// The text sent to the client before the connection is closed.
    pub fn message(self) -> Vec<u8> {
        let detail: &[u8] = match self {
            Self::BadCount => b"invalid multibulk length",
            Self::BadLength => b"invalid bulk length",
            Self::CommandTooLong => b"command too long",
            Self::MissingLineEnd => b"expected CRLF after argument",
            Self::Expected { marker, got } => {
                &[b"expected '", &[marker][..], b"', got '", &[got], b"'"].concat()
            }
        };
        [b"ERR Protocol error: ", detail].concat()
    }
}

/// Reads one command at a time, and remembers how far it got.
///
/// After `Incomplete`, call `parse` again with the same bytes plus the new
/// ones. Finished arguments are not read twice, so a command that arrives in
/// thousands of tiny pieces does not get slower and slower.
#[derive(Debug, Default)]
pub struct Parser {
    /// Everything before this position has been read.
    pos: usize,
    /// Arguments still to come. `None` until the `*` line has been read.
    missing: Option<usize>,
    /// Length of the argument being read. `None` until its `$` line is read.
    arg_len: Option<usize>,
    /// Where each finished argument sits in the input. This grows only when an
    /// argument has really arrived, never because of a claimed count.
    args: Vec<Range<usize>>,
}

impl Parser {
    /// Bytes of memory held by the parser itself, not counting the input.
    pub fn memory(&self) -> usize {
        self.args.capacity() * size_of::<Range<usize>>()
    }

    pub fn parse<'a>(&mut self, input: &'a [u8]) -> Parsed<'a> {
        match self.advance(input) {
            Ok(true) => {
                let args = self.args.iter().map(|r| &input[r.clone()]).collect();
                let used = self.pos;
                *self = Self::default();
                Parsed::Complete { args, used }
            }
            Ok(false) => Parsed::Incomplete,
            Err(error) => Parsed::Invalid(error),
        }
    }

    /// Reads as far as possible. Returns true when the command is complete.
    fn advance(&mut self, input: &[u8]) -> Result<bool, ProtocolError> {
        let mut missing = match self.missing {
            Some(n) => n,
            None => {
                let Some(line) = self.header(input, b'*', ProtocolError::BadCount)? else {
                    return Ok(false);
                };
                let count = parse_int(line).ok_or(ProtocolError::BadCount)?;
                // Zero and negative counts are legal and mean "no command".
                let count = usize::try_from(count).unwrap_or(0);
                if count > MAX_ARGS {
                    return Err(ProtocolError::BadCount);
                }
                self.missing = Some(count);
                count
            }
        };

        while missing > 0 {
            let len = match self.arg_len {
                Some(len) => len,
                None => {
                    let Some(line) = self.header(input, b'$', ProtocolError::BadLength)? else {
                        return Ok(false);
                    };
                    let len = parse_int(line)
                        .and_then(|n| usize::try_from(n).ok())
                        .filter(|&n| n <= MAX_ARG_LEN)
                        .ok_or(ProtocolError::BadLength)?;
                    // Checked before the bytes arrive, so they are never stored.
                    if self.pos + len + 2 > MAX_COMMAND_LEN {
                        return Err(ProtocolError::CommandTooLong);
                    }
                    self.arg_len = Some(len);
                    len
                }
            };

            let end = self.pos + len;
            let Some(line_end) = input.get(end..end + 2) else {
                return Ok(false);
            };
            if line_end != b"\r\n" {
                return Err(ProtocolError::MissingLineEnd);
            }
            self.args.push(self.pos..end);
            self.pos = end + 2;
            self.arg_len = None;
            missing -= 1;
            self.missing = Some(missing);
        }
        Ok(true)
    }

    /// Reads a line such as `*3\r\n` and returns the part after the marker, or
    /// `None` if the whole line has not arrived yet.
    fn header<'a>(
        &mut self,
        input: &'a [u8],
        marker: u8,
        bad_line: ProtocolError,
    ) -> Result<Option<&'a [u8]>, ProtocolError> {
        let rest = &input[self.pos..];
        let Some(&got) = rest.first() else {
            return Ok(None);
        };
        if got != marker {
            return Err(ProtocolError::Expected { marker, got });
        }
        let line = &rest[..rest.len().min(MAX_HEADER_LEN)];
        match line.windows(2).position(|pair| pair == b"\r\n") {
            Some(end) => {
                self.pos += end + 2;
                Ok(Some(&line[1..end]))
            }
            None if line.len() == MAX_HEADER_LEN => Err(bad_line),
            None => Ok(None),
        }
    }
}

/// Reads a whole number the way Redis does: no spaces, no `+`, no leading
/// zeros, and it must fit in 64 bits.
pub fn parse_int(text: &[u8]) -> Option<i64> {
    let digits = text.strip_prefix(b"-").unwrap_or(text);
    let canonical = match digits {
        [b'0'] => digits.len() == text.len(), // "0" is fine, "-0" is not
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    };
    if !canonical {
        return None;
    }
    // Fails only when the number does not fit.
    std::str::from_utf8(text).ok()?.parse().ok()
}

// ---------------------------------------------------------------- replies ---

/// `+OK\r\n`
pub fn write_simple(out: &mut Vec<u8>, text: &str) {
    out.push(b'+');
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(b"\r\n");
}

/// `-ERR something\r\n`. Line breaks inside the message become spaces, because
/// they would end the reply early.
pub fn write_error(out: &mut Vec<u8>, message: &[u8]) {
    out.push(b'-');
    out.extend(message.iter().map(|&b| match b {
        b'\r' | b'\n' => b' ',
        other => other,
    }));
    out.extend_from_slice(b"\r\n");
}

/// `:42\r\n`
pub fn write_int(out: &mut Vec<u8>, n: i64) {
    write_header(out, b':', n);
}

/// `$5\r\nhello\r\n`
pub fn write_bulk(out: &mut Vec<u8>, bytes: &[u8]) {
    write_header(out, b'$', bytes.len() as i64);
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\r\n");
}

/// The RESP2 reply for "no such key".
pub fn write_null(out: &mut Vec<u8>) {
    out.extend_from_slice(b"$-1\r\n");
}

/// The RESP3 reply for "no such key".
pub fn write_null_resp3(out: &mut Vec<u8>) {
    out.extend_from_slice(b"_\r\n");
}

/// Starts a RESP3 map; the caller then writes `pairs` keys and values.
pub fn write_map_resp3(out: &mut Vec<u8>, pairs: usize) {
    write_header(out, b'%', pairs as i64);
}

/// RESP3 plain text: `=<length>\r\ntxt:<text>\r\n`
pub fn write_text_resp3(out: &mut Vec<u8>, text: &str) {
    write_header(out, b'=', text.len() as i64 + 4);
    out.extend_from_slice(b"txt:");
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(b"\r\n");
}

/// Starts an array; the caller then writes `len` replies.
pub fn write_array(out: &mut Vec<u8>, len: usize) {
    write_header(out, b'*', len as i64);
}

fn write_header(out: &mut Vec<u8>, marker: u8, n: i64) {
    out.push(marker);
    write!(out, "{n}\r\n").expect("writing to a Vec cannot fail");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resp3_replies() {
        let mut out = Vec::new();
        write_map_resp3(&mut out, 1);
        write_null_resp3(&mut out);
        write_text_resp3(&mut out, "hi");
        assert_eq!(out, b"%1\r\n_\r\n=6\r\ntxt:hi\r\n");
    }

    fn parse(input: &[u8]) -> Parsed<'_> {
        Parser::default().parse(input)
    }

    fn invalid(input: &[u8]) -> ProtocolError {
        match parse(input) {
            Parsed::Invalid(error) => error,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn complete_command() {
        let input = b"*2\r\n$3\r\nGET\r\n$4\r\nname\r\n";
        assert_eq!(
            parse(input),
            Parsed::Complete {
                args: vec![b"GET", b"name"],
                used: input.len()
            }
        );
    }

    #[test]
    fn only_the_first_command_is_taken() {
        let input = b"*1\r\n$4\r\nPING\r\n*1\r\n$6\r\nDBSIZE\r\n";
        assert_eq!(
            parse(input),
            Parsed::Complete {
                args: vec![b"PING"],
                used: 14
            }
        );
    }

    #[test]
    fn binary_and_empty_arguments() {
        let input = b"*3\r\n$4\r\n\r\n\0\xff\r\n$0\r\n\r\n$1\r\n*\r\n";
        assert_eq!(
            parse(input),
            Parsed::Complete {
                args: vec![b"\r\n\0\xff", b"", b"*"],
                used: input.len()
            }
        );
    }

    #[test]
    fn every_prefix_is_incomplete() {
        let input = b"*2\r\n$4\r\nECHO\r\n$4\r\n\r\n\r\n\r\n";
        for cut in 0..input.len() {
            assert_eq!(parse(&input[..cut]), Parsed::Incomplete, "cut at {cut}");
        }
    }

    #[test]
    fn parser_can_be_reused_after_a_command() {
        let mut parser = Parser::default();
        for name in [&b"PING"[..], b"DBSIZE"] {
            let input = [
                format!("*1\r\n${}\r\n", name.len()).as_bytes(),
                name,
                b"\r\n",
            ]
            .concat();
            assert_eq!(
                parser.parse(&input),
                Parsed::Complete {
                    args: vec![name],
                    used: input.len()
                }
            );
        }
    }

    #[test]
    fn zero_and_negative_counts_are_empty_commands() {
        assert_eq!(
            parse(b"*0\r\n"),
            Parsed::Complete {
                args: vec![],
                used: 4
            }
        );
        assert_eq!(
            parse(b"*-1\r\n"),
            Parsed::Complete {
                args: vec![],
                used: 5
            }
        );
    }

    #[test]
    fn damaged_input_is_invalid() {
        use ProtocolError::*;
        assert_eq!(
            invalid(b"PING\r\n"),
            Expected {
                marker: b'*',
                got: b'P'
            }
        );
        assert_eq!(
            invalid(b"*1\r\n:1\r\n"),
            Expected {
                marker: b'$',
                got: b':'
            }
        );
        for count in [
            "",
            "x",
            "+1",
            "01",
            "-0",
            "1 ",
            "1\n",
            "99999999999999999999",
        ] {
            assert_eq!(
                invalid(format!("*{count}\r\n").as_bytes()),
                BadCount,
                "{count:?}"
            );
        }
        for len in ["", "x", "-1", "+1", "01", "99999999999999999999"] {
            assert_eq!(
                invalid(format!("*1\r\n${len}\r\n").as_bytes()),
                BadLength,
                "{len:?}"
            );
        }
        assert_eq!(invalid(b"*1\r\n$4\r\nPINGxx"), MissingLineEnd);
        assert_eq!(invalid(b"*1\r\n$4\r\nPING\rx"), MissingLineEnd);
        assert_eq!(invalid(b"*1\r\n$3\r\nPING\r\n"), MissingLineEnd);
    }

    #[test]
    fn header_line_has_a_maximum_length() {
        assert_eq!(parse(&[b'*'; 1]), Parsed::Incomplete);
        let mut line = vec![b'*'];
        line.resize(MAX_HEADER_LEN - 1, b'1');
        assert_eq!(parse(&line), Parsed::Incomplete);
        line.push(b'1');
        assert_eq!(invalid(&line), ProtocolError::BadCount);
    }

    #[test]
    fn argument_count_limit() {
        let header = |n: usize| format!("*{n}\r\n").into_bytes();
        assert_eq!(parse(&header(MAX_ARGS)), Parsed::Incomplete);
        assert_eq!(invalid(&header(MAX_ARGS + 1)), ProtocolError::BadCount);
    }

    #[test]
    fn argument_length_limit() {
        let header = |n: usize| format!("*1\r\n${n}\r\n").into_bytes();
        assert_eq!(parse(&header(MAX_ARG_LEN)), Parsed::Incomplete);
        assert_eq!(invalid(&header(MAX_ARG_LEN + 1)), ProtocolError::BadLength);
    }

    #[test]
    fn largest_argument_is_accepted() {
        let mut input = format!("*1\r\n${MAX_ARG_LEN}\r\n").into_bytes();
        input.resize(input.len() + MAX_ARG_LEN, b'v');
        input.extend_from_slice(b"\r\n");
        let Parsed::Complete { args, used } = parse(&input) else {
            panic!("not complete");
        };
        assert_eq!((args[0].len(), used), (MAX_ARG_LEN, input.len()));
    }

    #[test]
    fn whole_command_limit() {
        // Two arguments of 16 MiB fit one by one, but not together. The error
        // comes from the claimed length, before the second one is sent.
        let mut input = format!("*2\r\n${MAX_ARG_LEN}\r\n").into_bytes();
        input.resize(input.len() + MAX_ARG_LEN, b'v');
        input.extend_from_slice(format!("\r\n${MAX_ARG_LEN}\r\n").as_bytes());
        assert_eq!(invalid(&input), ProtocolError::CommandTooLong);
    }

    #[test]
    fn claimed_sizes_do_not_reserve_memory() {
        let mut parser = Parser::default();
        let input = format!("*{MAX_ARGS}\r\n${MAX_ARG_LEN}\r\nabc").into_bytes();
        assert_eq!(parser.parse(&input), Parsed::Incomplete);
        assert_eq!(parser.args.capacity(), 0);
    }

    #[test]
    fn integers_are_strict() {
        for (text, want) in [
            ("0", Some(0)),
            ("-1", Some(-1)),
            ("9223372036854775807", Some(i64::MAX)),
            ("-9223372036854775808", Some(i64::MIN)),
            ("9223372036854775808", None),
            ("-9223372036854775809", None),
            ("", None),
            ("-", None),
            ("-0", None),
            ("+1", None),
            ("007", None),
            (" 1", None),
            ("1 ", None),
            ("1.0", None),
            ("--1", None),
        ] {
            assert_eq!(parse_int(text.as_bytes()), want, "{text:?}");
        }
    }

    #[test]
    fn replies() {
        let mut out = Vec::new();
        write_simple(&mut out, "OK");
        write_error(&mut out, b"ERR a\r\nb");
        write_int(&mut out, i64::MIN);
        write_array(&mut out, 2);
        write_bulk(&mut out, b"\r\n");
        write_null(&mut out);
        assert_eq!(
            out,
            b"+OK\r\n-ERR a  b\r\n:-9223372036854775808\r\n*2\r\n$2\r\n\r\n\r\n$-1\r\n"
        );
    }
}
