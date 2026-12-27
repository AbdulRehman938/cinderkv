use std::env;
use std::net::{Ipv4Addr, TcpListener};
use std::process::ExitCode;

use kv_server::{DISPLAY_NAME, cmd::Db, net};

const DEFAULT_PORT: u16 = 6379;
const USAGE: &str = "usage: kv-server [--port PORT]    (port 0 picks a free one)";

fn main() -> ExitCode {
    let port = match read_port() {
        Ok(port) => port,
        Err(message) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(port) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cannot serve on port {port}: {error}");
            ExitCode::FAILURE
        }
    }
}

fn read_port() -> Result<u16, String> {
    let mut port = DEFAULT_PORT;
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg != "--port" {
            return Err(format!("unknown option: {}", arg.display()));
        }
        let value = args.next().ok_or("--port needs a number")?;
        port = value
            .to_str()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| format!("not a valid port: {}", value.display()))?;
    }
    Ok(port)
}

fn run(port: u16) -> std::io::Result<()> {
    // Only programs on this computer can connect: there is no password.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    println!("{DISPLAY_NAME} listening on {}", listener.local_addr()?);
    net::serve(&listener, &mut Db::default())
}
