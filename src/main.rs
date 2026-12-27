use std::env;
use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::ExitCode;

use cinderkv::DISPLAY_NAME;
use cinderkv::db::Db;
use cinderkv::log::Fsync;
use cinderkv::net::{Limits, Server};

const USAGE: &str = "\
usage: cinderkv [options]
  --port PORT          default 6379; 0 picks a free one
  --bind ADDRESS       default 127.0.0.1, which only this computer can reach.
                       There is no password, so any other address is dangerous
  --max-clients N      default 10000
  --max-buffers BYTES  memory for all client buffers together, default 268435456
  --log-file PATH      save every change there; without it, data lives only in memory
  --fsync MODE         when changes must reach the disk itself:
                       always (before the reply) or everysec (default)";

struct Options {
    address: SocketAddr,
    limits: Limits,
    log_file: Option<PathBuf>,
    fsync: Fsync,
}

fn main() -> ExitCode {
    let options = match read_options() {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn read_options() -> Result<Options, String> {
    let mut options = Options {
        address: (Ipv4Addr::LOCALHOST, 6379).into(),
        limits: Limits::default(),
        log_file: None,
        fsync: Fsync::EverySecond,
    };
    let mut fsync = None;
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let name = arg.to_string_lossy();
        let mut value = || args.next().ok_or(format!("{name} needs a value"));
        let bad = |value: &OsString| format!("not a valid value for {name}: {}", value.display());
        let at_least_1 = |value: OsString| match number(&value) {
            Some(n) if n > 0 => Ok(n),
            _ => Err(bad(&value)),
        };
        match &*name {
            "--port" => {
                let value = value()?;
                let port = number(&value).and_then(|n| n.try_into().ok());
                options.address.set_port(port.ok_or_else(|| bad(&value))?);
            }
            "--bind" => {
                let value = value()?;
                let ip: Option<IpAddr> = value.to_str().and_then(|v| v.parse().ok());
                options.address.set_ip(ip.ok_or_else(|| bad(&value))?);
            }
            "--max-clients" => options.limits.max_clients = at_least_1(value()?)?,
            "--max-buffers" => options.limits.max_buffers = at_least_1(value()?)?,
            "--log-file" => options.log_file = Some(value()?.into()),
            "--fsync" => {
                let value = value()?;
                fsync = Some(match value.to_str() {
                    Some("always") => Fsync::Always,
                    Some("everysec") => Fsync::EverySecond,
                    _ => return Err(bad(&value)),
                });
            }
            _ => return Err(format!("unknown option: {name}")),
        }
    }
    if let Some(fsync) = fsync {
        if options.log_file.is_none() {
            // Someone who asks for this expects that the data is saved.
            return Err("--fsync has no effect without --log-file".into());
        }
        options.fsync = fsync;
    }
    Ok(options)
}

fn number(value: &OsString) -> Option<usize> {
    value.to_str()?.parse().ok()
}

fn run(options: &Options) -> Result<(), String> {
    let network = |error| {
        let (ip, port) = (options.address.ip(), options.address.port());
        format!("cannot serve on address {ip}, port {port}: {error}")
    };
    let listener = TcpListener::bind(options.address).map_err(network)?;
    let address = listener.local_addr().map_err(network)?;
    let mut db = Db::default();
    if let Some(path) = &options.log_file {
        db.open_log(path, options.fsync)?;
    }
    let server = Server::new(listener, options.limits).map_err(network)?;
    if !address.ip().is_loopback() {
        eprintln!(
            "WARNING: {} can be reached from outside this computer, and there is no password. \
             Anyone who can connect can read, change and delete all data.",
            address.ip()
        );
    }
    println!("{DISPLAY_NAME} listening on {address}");
    let result = server.run(&mut db).map_err(network);
    // Also after an error: whatever happened, keep the data.
    let closed = db.close_log();
    result.and(closed.map_err(|error| format!("the log file may be incomplete: {error}")))
}
