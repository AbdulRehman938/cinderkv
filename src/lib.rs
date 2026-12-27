//! A small in-memory data store that speaks the RESP2 protocol.
//!
//! `resp`, `cmd`, `conn`, `session`, `table` and `store` never touch sockets, so they can be tested
//! alone. Only `net` knows about the network.

pub mod cmd;
pub mod conn;
pub mod db;
pub mod expiry;
pub mod log;
pub mod net;
pub mod resp;
pub mod session;
mod store;
pub mod table;

/// The only place in the code where the working name appears.
pub const DISPLAY_NAME: &str = "redisNinja";
