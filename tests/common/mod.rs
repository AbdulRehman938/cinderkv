//! Helpers shared by the test files.
#![allow(dead_code)] // each test file uses only some of them

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Encodes one command the way clients send it.
pub fn encode<A: AsRef<[u8]>>(args: &[A]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", args.len()).into_bytes();
    for arg in args {
        let arg = arg.as_ref();
        out.extend(format!("${}\r\n", arg.len()).as_bytes());
        out.extend(arg);
        out.extend(b"\r\n");
    }
    out
}

/// Encodes a command written as words.
pub fn words(line: &str) -> Vec<u8> {
    encode(&line.split(' ').collect::<Vec<_>>())
}

/// Our real server program on a free port. It stops when the test ends.
pub struct Server {
    child: Child,
    pub addr: SocketAddr,
}

impl Server {
    pub fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kv-server"))
            .args(["--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("server starts");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let addr = line.trim().rsplit(' ').next().unwrap().parse();
        Self {
            child,
            addr: addr.unwrap_or_else(|_| panic!("no address in {line:?}")),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn connect(addr: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(addr).expect("server accepts connections");
    // A test must fail, not hang, when a reply never comes.
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
}

const END: &[u8] = b"end-of-test-7f3a";

/// Sends raw bytes on a new connection and returns every reply byte. An extra
/// ECHO marks the end; its reply is removed. If the server closes the
/// connection first, returns what it sent before that.
pub fn exchange(addr: SocketAddr, input: &[u8]) -> Vec<u8> {
    let mut stream = connect(addr);
    let end_command = encode(&[b"ECHO", END]);
    stream.write_all(&[input, &end_command].concat()).unwrap();
    let end_reply = [b"$16\r\n", END, b"\r\n"].concat();
    let mut reply = Vec::new();
    let mut chunk = [0; 64 * 1024];
    loop {
        match stream.read(&mut chunk).expect("a reply within 10 seconds") {
            0 => return reply,
            n => reply.extend_from_slice(&chunk[..n]),
        }
        if reply.ends_with(&end_reply) {
            reply.truncate(reply.len() - end_reply.len());
            return reply;
        }
    }
}
