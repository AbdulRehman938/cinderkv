use std::env;
use std::net::{Ipv4Addr, TcpListener};
use std::process::ExitCode;

use kv_server::DISPLAY_NAME;
use kv_server::cmd::Db;
use kv_server::net::{Limits, Server};

const USAGE: &str = "\
usage: kv-server [options]
  --port PORT          default 6379; 0 picks a free one
  --max-clients N      default 10000
  --max-buffers BYTES  memory for all client buffers together, default 268435456";

struct Options {
    port: u16,
    limits: Limits,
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
        Err(error) => {
            eprintln!("cannot serve on port {}: {error}", options.port);
            ExitCode::FAILURE
        }
    }
}

fn read_options() -> Result<Options, String> {
    let mut options = Options {
        port: 6379,
        limits: Limits::default(),
    };
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let name = arg.to_string_lossy();
        if !matches!(&*name, "--port" | "--max-clients" | "--max-buffers") {
            return Err(format!("unknown option: {name}"));
        }
        let value = args.next().ok_or(format!("{name} needs a number"))?;
        let bad = || format!("not a valid value for {name}: {}", value.display());
        let number: usize = value
            .to_str()
            .and_then(|v| v.parse().ok())
            .ok_or_else(bad)?;
        match &*name {
            "--port" => options.port = number.try_into().map_err(|_| bad())?,
            _ if number == 0 => return Err(bad()),
            "--max-clients" => options.limits.max_clients = number,
            _ => options.limits.max_buffers = number,
        }
    }
    Ok(options)
}

fn run(options: &Options) -> std::io::Result<()> {
    // Only programs on this computer can connect: there is no password.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, options.port))?;
    let address = listener.local_addr()?;
    let server = Server::new(listener, options.limits)?;
    println!("{DISPLAY_NAME} listening on {address}");
    server.run(&mut Db::default())
}
