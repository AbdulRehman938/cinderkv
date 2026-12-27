//! The network layer: a blocking server that serves one client at a time.
//!
//! This is the simple version. While one client is connected, others wait, and
//! a client that stops reading its replies holds everyone up. The event loop
//! replaces it in Phase 3 and keeps `Session` unchanged.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};

use crate::cmd::Db;
use crate::session::{Session, Step};

/// Bytes taken from the socket at once.
const READ_SIZE: usize = 16 * 1024;
/// Replies are sent once this many bytes are waiting, even in mid-batch.
const FLUSH_SIZE: usize = 64 * 1024;

/// Serves clients one after another, forever.
pub fn serve(listener: &TcpListener, db: &mut Db) -> io::Result<()> {
    loop {
        let (stream, _) = listener.accept()?;
        // A client that disconnects at a bad moment must not stop the server.
        if let Err(error) = serve_client(stream, db) {
            eprintln!("client connection ended: {error}");
        }
    }
}

fn serve_client(mut stream: TcpStream, db: &mut Db) -> io::Result<()> {
    stream.set_nodelay(true)?; // send small replies at once
    let mut session = Session::default();
    let mut chunk = [0; READ_SIZE];
    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => return Ok(()), // the client closed the connection
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        session.feed(&chunk[..n]);

        let mut out = Vec::new();
        loop {
            let step = session.step(db, &mut out);
            if step != Step::Ran || out.len() >= FLUSH_SIZE {
                stream.write_all(&out)?;
                out.clear();
            }
            match step {
                Step::Ran => {}
                Step::NeedInput => break,
                Step::Close => return Ok(()),
            }
        }
    }
}
