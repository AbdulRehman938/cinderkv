//! Helpers shared by the test files.
#![allow(dead_code)] // each test file uses only some of them

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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

pub const PROGRAM: &str = env!("CARGO_BIN_EXE_kv-server");

/// Our real server program on a free port. It stops when the test ends.
pub struct Server {
    child: Child,
    /// The child is strace, and the server is strace's child.
    traced: bool,
    pub addr: SocketAddr,
}

impl Server {
    pub fn start() -> Self {
        Self::start_with(&[])
    }

    pub fn start_with(options: &[&str]) -> Self {
        Self::launch(Command::new(PROGRAM).args(options))
    }

    /// Starts the server through any command that ends up running it.
    pub fn launch(command: &mut Command) -> Self {
        let traced = command.get_program() == "strace";
        let mut child = command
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
            traced,
            addr: addr.unwrap_or_else(|_| panic!("no address in {line:?}")),
        }
    }
}

impl Server {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Sends a signal such as "TERM", and returns the exit code.
    pub fn stop(&mut self, signal: &str) -> Option<i32> {
        let pid = self.pid().to_string();
        let mut kill = if self.traced {
            let mut kill = Command::new("pkill");
            kill.args([&format!("-{signal}"), "-P", &pid]);
            kill
        } else {
            let mut kill = Command::new("kill");
            kill.args(["-s", signal, &pid]);
            kill
        };
        assert!(kill.status().unwrap().success());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the server ignored SIG{signal}");
    }

    /// Memory really used, in KiB.
    pub fn memory_kib(&self) -> usize {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.pid())).unwrap();
        let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    pub fn open_files(&self) -> usize {
        std::fs::read_dir(format!("/proc/{}/fd", self.pid()))
            .unwrap()
            .count()
    }

    /// CPU time used so far, in clock ticks of 10 ms.
    fn cpu_ticks(&self) -> u64 {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", self.pid())).unwrap();
        let fields: Vec<&str> = stat.rsplit(") ").next().unwrap().split(' ').collect();
        fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
    }

    /// Fails if the server is busy although it has nothing to do.
    pub fn assert_not_spinning(&self) {
        let before = self.cpu_ticks();
        std::thread::sleep(Duration::from_secs(1));
        let used = self.cpu_ticks() - before;
        assert!(used < 20, "used {used}% CPU while it had nothing to do");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.traced {
            // Killing strace first would leave the server running. SIGKILL
            // cannot get lost on its way, and strace ends when the server does.
            let _ = Command::new("pkill")
                .args(["-KILL", "-P", &self.pid().to_string()])
                .status();
        } else {
            let _ = self.child.kill();
        }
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

/// Sends one command on an open connection and checks the reply.
pub fn ask(stream: &mut TcpStream, line: &str, want: &str) {
    stream.write_all(&words(line)).unwrap();
    expect(stream, want.as_bytes());
}

pub fn expect(stream: &mut TcpStream, want: &[u8]) {
    let mut reply = vec![0; want.len()];
    stream
        .read_exact(&mut reply)
        .expect("a reply within 10 seconds");
    assert!(
        reply == want,
        "got {}",
        reply[..reply.len().min(200)].escape_ascii()
    );
}

/// Waits until something becomes true, for at most 5 seconds.
pub fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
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
