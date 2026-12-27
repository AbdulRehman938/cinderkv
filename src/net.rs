//! The network layer: one thread serves every client with epoll.
//!
//! epoll reports which sockets are ready. Each ready client gets one short
//! *turn*: send what is waiting, read once, run the commands, send the replies.
//! Then the next client has its turn. No socket call ever waits.
//!
//! With a log file, replies to writes wait until the end of the round. Then all
//! changes of the round are saved together, and only after that the replies are
//! sent. So one flush of the disk serves many clients.
//!
//! epoll is used "level-triggered": it keeps reporting a socket until its data
//! has been handled, so a turn may stop early without losing anything.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::Range;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use rustix::buffer::spare_capacity;
use rustix::event::epoll::{self, EventData, EventFlags};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use signal_hook::consts::{SIGINT, SIGTERM};

use crate::db::{Db, system_time};
use crate::resp;
use crate::session::{Session, Step, release_unused};

/// Bytes taken from a socket in one turn. This also limits how many small
/// commands one client can run before the others get their turn.
const READ_SIZE: usize = 16 * 1024;
/// Replies are sent once this many bytes are waiting, even in mid-batch.
const FLUSH_SIZE: usize = 64 * 1024;
/// A client that got this many bytes of replies must let others go first.
const TURN_OUTPUT: usize = 1024 * 1024;
/// New connections accepted before existing clients get a turn.
const ACCEPTS_PER_TURN: usize = 64;
/// How long to wait after the system refused to give us another connection.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
/// Open files kept free for everything that is not a client.
const SPARE_FILES: u64 = 32;
/// Housekeeping of the data: how much to do after each round of clients, and how
/// much in each pause when nobody needs anything.
const TIDY_BUSY: usize = 16;
const TIDY_IDLE: usize = 128;
/// Events taken from epoll at once.
const EVENTS: usize = 256;
/// The reply to a write that could not be saved. The data in memory has changed
/// already, and part of the record may even be in the file.
const NOT_SAVED: &[u8] = b"ERR this write may be lost, because the log file failed";

// Names for the two epoll entries that are not clients. Client ids follow, and
// are never used twice, so a late event cannot reach the wrong client.
const LISTENER: u64 = 0;
const SIGNAL: u64 = 1;
const FIRST_CLIENT: u64 = 2;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// More connections than this are refused with an error.
    pub max_clients: usize,
    /// Memory for the input and output of all clients together, in bytes. Above
    /// it, the client that uses the most is disconnected.
    pub max_buffers: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_clients: 10_000,
            max_buffers: 256 * 1024 * 1024,
        }
    }
}

struct Connection {
    stream: TcpStream,
    session: Session,
    /// Replies, of which the first `sent` bytes are already on their way.
    out: Vec<u8>,
    sent: usize,
    /// Where in `out` the replies to writes are that are not saved yet.
    unsaved: Vec<Range<usize>>,
    /// What epoll currently watches for this client.
    watching: EventFlags,
    /// The input may still hold complete commands.
    more_commands: bool,
    /// Close as soon as the output is sent.
    closing: bool,
    /// Buffer memory of this client that is included in the server's total.
    counted: usize,
}

/// What a client needs after its turn.
enum After {
    /// Nothing until its socket is ready again.
    Wait,
    /// Another turn soon, whatever the socket does.
    Again,
    /// Its replies can be sent once the log is saved.
    Save,
    Close,
}

impl Connection {
    fn turn(&mut self, db: &mut Db, chunk: &mut [u8]) -> io::Result<After> {
        // While replies cannot be sent, nothing is read and no command runs.
        // That is what keeps the memory of a client that never reads bounded.
        if !self.flush()? {
            return Ok(After::Wait);
        }
        if self.closing {
            return Ok(After::Close);
        }

        if !self.more_commands {
            match self.stream.read(chunk) {
                Ok(0) => return Ok(After::Close), // the client is gone
                Ok(n) => self.session.feed(&chunk[..n]),
                Err(e) if is_temporary(&e) => return Ok(After::Wait),
                Err(e) => return Err(e),
            }
            self.more_commands = true;
        }

        let mut produced = 0;
        while self.more_commands {
            let (start, writes) = (self.out.len(), db.unsaved_writes());
            let step = self.session.step(db, &mut self.out);
            if db.unsaved_writes() > writes {
                self.unsaved.push(start..self.out.len());
            }
            match step {
                Step::Ran if self.out.len() >= FLUSH_SIZE => {
                    if db.unsaved_writes() > 0 {
                        return Ok(After::Save);
                    }
                    produced += self.out.len();
                    if !self.flush()? {
                        return Ok(After::Wait);
                    }
                    if produced >= TURN_OUTPUT {
                        return Ok(After::Again);
                    }
                }
                Step::Ran => {}
                Step::NeedInput => self.more_commands = false,
                Step::Close => {
                    self.more_commands = false;
                    self.closing = true;
                }
            }
        }

        // Also when the unsaved writes came from other clients: a reply could
        // show their changes, which may still get lost.
        if db.unsaved_writes() > 0 && !self.out.is_empty() {
            return Ok(After::Save);
        }
        self.send_all()
    }

    /// Continues after `After::Save`. `saved` says whether saving worked.
    fn after_save(&mut self, saved: bool) -> io::Result<After> {
        let unsaved = std::mem::take(&mut self.unsaved);
        if !saved {
            let old = std::mem::take(&mut self.out);
            let mut end = 0;
            for reply in unsaved {
                self.out.extend_from_slice(&old[end..reply.start]);
                resp::write_error(&mut self.out, NOT_SAVED);
                end = reply.end;
            }
            self.out.extend_from_slice(&old[end..]);
        }
        self.send_all()
    }

    fn send_all(&mut self) -> io::Result<After> {
        Ok(match self.flush()? {
            false => After::Wait,
            true if self.closing => After::Close,
            true if self.more_commands => After::Again,
            true => After::Wait,
        })
    }

    /// Sends waiting output with at most one write. Returns true when nothing
    /// is left. A partial write counts as "not now": epoll reports the socket
    /// again as soon as it can take more.
    fn flush(&mut self) -> io::Result<bool> {
        if self.out.is_empty() {
            return Ok(true);
        }
        match self.stream.write(&self.out[self.sent..]) {
            Ok(n) => self.sent += n,
            Err(e) if is_temporary(&e) => {}
            Err(e) => return Err(e),
        }
        if self.sent < self.out.len() {
            return Ok(false);
        }
        self.out.clear();
        self.sent = 0;
        release_unused(&mut self.out);
        Ok(true)
    }

    fn memory(&self) -> usize {
        self.session.memory() + self.out.capacity()
    }
}

fn is_temporary(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

pub struct Server {
    epoll: OwnedFd,
    listener: TcpListener,
    /// Becomes readable when SIGTERM or SIGINT arrives.
    signals: UnixStream,
    limits: Limits,
    clients: BTreeMap<u64, Connection>,
    next_id: u64,
    /// Buffer memory of all clients together.
    buffers: usize,
    /// Clients that need a turn even if their socket reports nothing.
    queue: Vec<u64>,
    /// Clients whose replies wait until the log is saved.
    waiting: Vec<u64>,
    /// Set while no connections are accepted, because the system refused one.
    accept_again_at: Option<Instant>,
    /// The last attempt to accept failed. Used to report a problem only once.
    accept_failed: bool,
}

impl Server {
    pub fn new(listener: TcpListener, mut limits: Limits) -> io::Result<Self> {
        let possible = raise_file_limit(limits.max_clients);
        if possible < limits.max_clients {
            eprintln!("open-file limit allows only {possible} clients");
            limits.max_clients = possible;
        }

        listener.set_nonblocking(true)?;
        let (signals, signal_sender) = UnixStream::pair()?;
        signals.set_nonblocking(true)?;
        for signal in [SIGTERM, SIGINT] {
            signal_hook::low_level::pipe::register(signal, signal_sender.try_clone()?)?;
        }

        let epoll = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        epoll::add(
            &epoll,
            &listener,
            EventData::new_u64(LISTENER),
            EventFlags::IN,
        )?;
        epoll::add(&epoll, &signals, EventData::new_u64(SIGNAL), EventFlags::IN)?;
        Ok(Self {
            epoll,
            listener,
            signals,
            limits,
            clients: BTreeMap::new(),
            next_id: FIRST_CLIENT,
            buffers: 0,
            queue: Vec::new(),
            waiting: Vec::new(),
            accept_again_at: None,
            accept_failed: false,
        })
    }

    /// Serves clients until SIGTERM or SIGINT arrives.
    pub fn run(mut self, db: &mut Db) -> io::Result<()> {
        let mut chunk = vec![0; READ_SIZE]; // shared: turns never overlap
        let mut events = Vec::with_capacity(EVENTS);
        let mut tidy_after = None;
        let mut stop = false;
        loop {
            events.clear();
            let timeout = self
                .wait_time(tidy_after)
                .map(|t| t.try_into().expect("a short time"));
            match epoll::wait(&self.epoll, spare_capacity(&mut events), timeout.as_ref()) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }

            // Queued clients first; then those with an event, but not twice.
            let queue = std::mem::take(&mut self.queue);
            for &id in &queue {
                self.serve(id, db, &mut chunk);
            }
            for event in &events {
                let data = event.data; // the event itself is a packed struct
                match data.u64() {
                    LISTENER => self.accept_clients(),
                    SIGNAL => {
                        let _ = self.signals.read(&mut chunk);
                        stop = true; // but finish this round
                    }
                    id if queue.contains(&id) => {}
                    id => self.serve(id, db, &mut chunk),
                }
            }
            self.resume_accepting()?;

            let idle = events.is_empty() && self.queue.is_empty();
            db.set_time(system_time());
            tidy_after = db.tidy(if idle { TIDY_IDLE } else { TIDY_BUSY });

            let saved = db.save();
            for id in std::mem::take(&mut self.waiting) {
                if let Some(client) = self.clients.get_mut(&id) {
                    let after = client.after_save(saved).unwrap_or(After::Close);
                    self.finish_turn(id, after);
                }
            }
            if stop {
                return Ok(());
            }
        }
    }

    /// How long epoll may wait. `None` means until something happens.
    fn wait_time(&self, tidy_after: Option<Duration>) -> Option<Duration> {
        if !self.queue.is_empty() {
            return Some(Duration::ZERO);
        }
        // Rounded up, so that the pause is over when epoll returns.
        let accept = self
            .accept_again_at
            .map(|at| at.saturating_duration_since(Instant::now()) + Duration::from_millis(1));
        accept.into_iter().chain(tidy_after).min()
    }

    /// Gives one client a turn.
    fn serve(&mut self, id: u64, db: &mut Db, chunk: &mut [u8]) {
        // The client may have been disconnected after epoll reported it.
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };

        db.set_time(system_time());
        // An error means the connection broke. That is normal; just close it.
        let after = client.turn(db, chunk).unwrap_or(After::Close);
        self.finish_turn(id, after);
    }

    fn finish_turn(&mut self, id: u64, after: After) {
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        match after {
            After::Close => return self.disconnect(id),
            After::Again => self.queue.push(id),
            After::Save => self.waiting.push(id),
            After::Wait => {}
        }

        // Watch for one thing only: room to send if output is waiting, new
        // input otherwise. This is how reading stops for a client that does
        // not take its replies.
        let wanted = if matches!(after, After::Save) {
            client.watching // decided after saving
        } else if client.out.is_empty() {
            EventFlags::IN
        } else {
            EventFlags::OUT
        };
        if client.watching != wanted {
            let changed =
                epoll::modify(&self.epoll, &client.stream, EventData::new_u64(id), wanted);
            if changed.is_err() {
                return self.disconnect(id);
            }
            client.watching = wanted;
        }

        let memory = client.memory();
        self.buffers = self.buffers - client.counted + memory;
        client.counted = memory;
        while self.buffers > self.limits.max_buffers {
            self.disconnect_largest();
        }
    }

    fn disconnect(&mut self, id: u64) {
        if let Some(client) = self.clients.remove(&id) {
            self.buffers -= client.counted;
            // Dropping the stream closes it, which also removes it from epoll.
        }
    }

    fn disconnect_largest(&mut self) {
        let largest = self.clients.iter().max_by_key(|(_, c)| c.counted);
        let (&id, client) = largest.expect("buffers in use belong to a client");
        eprintln!(
            "client buffers are full: disconnecting client {id}, which uses {} bytes",
            client.counted
        );
        self.disconnect(id);
    }

    fn accept_clients(&mut self) {
        for _ in 0..ACCEPTS_PER_TURN {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    self.accept_failed = false;
                    // If this fails, the new connection is dropped and closed.
                    let _ = self.add_client(stream);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::Interrupted | ErrorKind::ConnectionAborted
                    ) => {}
                Err(e) => {
                    // Usually: too many open files. The connection stays in the
                    // kernel's queue, so epoll would report it again at once,
                    // and we would use 100% CPU. Stop watching for a moment.
                    if !self.accept_failed {
                        eprintln!("cannot accept connections, will keep trying: {e}");
                        self.accept_failed = true;
                    }
                    if self.watch_listener(EventFlags::empty()).is_ok() {
                        self.accept_again_at = Some(Instant::now() + ACCEPT_PAUSE);
                    }
                    return;
                }
            }
        }
    }

    fn resume_accepting(&mut self) -> io::Result<()> {
        if self.accept_again_at.is_some_and(|at| at <= Instant::now()) {
            self.watch_listener(EventFlags::IN)?;
            self.accept_again_at = None;
        }
        Ok(())
    }

    fn watch_listener(&self, flags: EventFlags) -> io::Result<()> {
        epoll::modify(
            &self.epoll,
            &self.listener,
            EventData::new_u64(LISTENER),
            flags,
        )?;
        Ok(())
    }

    fn add_client(&mut self, mut stream: TcpStream) -> io::Result<()> {
        stream.set_nonblocking(true)?;
        if self.clients.len() >= self.limits.max_clients {
            stream.write_all(b"-ERR max number of clients reached\r\n")?;
            return Ok(());
        }
        stream.set_nodelay(true)?; // send small replies at once

        let id = self.next_id;
        self.next_id += 1;
        epoll::add(&self.epoll, &stream, EventData::new_u64(id), EventFlags::IN)?;
        let client = Connection {
            stream,
            session: Session::new(id),
            out: Vec::new(),
            sent: 0,
            unsaved: Vec::new(),
            watching: EventFlags::IN,
            more_commands: false,
            closing: false,
            counted: 0,
        };
        self.clients.insert(id, client);
        Ok(())
    }
}

/// Every connection is an open file, and the system limits those per program.
/// Raises the limit as far as needed and allowed. Returns how many of `clients`
/// fit.
fn raise_file_limit(clients: usize) -> usize {
    let needed = clients as u64 + SPARE_FILES;
    let mut limit = getrlimit(Resource::Nofile);
    // `None` means unlimited.
    if limit.current.is_some_and(|current| current < needed) {
        let raised = limit.maximum.map_or(needed, |max| max.min(needed));
        let new = Rlimit {
            current: Some(raised),
            maximum: limit.maximum,
        };
        if setrlimit(Resource::Nofile, new).is_ok() {
            limit = new;
        }
    }
    match limit.current {
        Some(current) => clients.min(current.saturating_sub(SPARE_FILES).max(1) as usize),
        None => clients,
    }
}
