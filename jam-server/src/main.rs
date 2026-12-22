//! `oxytide-jam-server`: the relay for Oxytide jams, for anyone to run.
//!
//! It passes sealed messages between the people in a room and cannot read them: it never learns
//! what is played. See docs/jam-server.md.

use std::net::SocketAddr;
use std::time::Duration;

use jam_proto::frame::DEFAULT_PORT;
use jam_proto::relay::{Limits, Relay};

const HELP: &str = "\
oxytide-jam-server: relay for Oxytide jams

Usage: oxytide-jam-server [--listen ADDR]... [--max-rooms N] [--max-members N] [--max-per-ip N]

  --listen ADDR      address to listen on, may be given more than once
                     (default [::]:7743, or 0.0.0.0:7743 without IPv6)
  --max-rooms N      rooms at once (default 256)
  --max-members N    people per room (default 16)
  --max-per-ip N     connections from one address (default 8)
  --version          print the version
  --help             print this help

RUST_LOG sets the log level (default info).";

#[derive(Debug)]
struct Args {
    listen: Vec<SocketAddr>,
    /// No `--listen` was given: fall back to IPv4 if IPv6 is not there.
    default_listen: bool,
    limits: Limits,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut listen = Vec::new();
    let mut limits = Limits::default();
    let mut args = args;
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        let count = |v: String| v.parse::<usize>().ok().filter(|&n| n > 0).ok_or_else(|| format!("{arg}: not a positive number: {v}"));
        match arg.as_str() {
            "--listen" => {
                let v = value()?;
                listen.push(v.parse::<SocketAddr>().map_err(|_| format!("--listen: not an address like 0.0.0.0:7743: {v}"))?);
            }
            "--max-rooms" => limits.max_rooms = count(value()?)?,
            "--max-members" => limits.max_members = count(value()?)?,
            "--max-per-ip" => limits.max_per_ip = count(value()?)?,
            _ => return Err(format!("unknown option {arg} (see --help)")),
        }
    }
    let default_listen = listen.is_empty();
    if default_listen {
        listen.push(SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, DEFAULT_PORT)));
    }
    Ok(Args { listen, default_listen, limits })
}

fn main() -> std::process::ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        return std::process::ExitCode::SUCCESS;
    }
    if raw.iter().any(|a| a == "--version" || a == "-V") {
        println!("oxytide-jam-server {}", env!("CARGO_PKG_VERSION"));
        return std::process::ExitCode::SUCCESS;
    }
    let args = match parse_args(raw.into_iter()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return std::process::ExitCode::from(2);
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            log::error!("could not start: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    rt.block_on(run(args))
}

async fn run(args: Args) -> std::process::ExitCode {
    let relay = Relay::new(args.limits);
    let mut bound = 0;
    for addr in &args.listen {
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) if args.default_listen => {
                let v4 = SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, DEFAULT_PORT));
                log::info!("{addr} is not available ({e}), trying {v4}");
                match tokio::net::TcpListener::bind(v4).await {
                    Ok(l) => l,
                    Err(e) => {
                        log::error!("cannot listen on {v4}: {e}");
                        continue;
                    }
                }
            }
            Err(e) => {
                log::error!("cannot listen on {addr}: {e}");
                continue;
            }
        };
        if let Ok(a) = listener.local_addr() {
            log::info!("listening on {a}");
            // the same port on UDP: probes for direct jams
            match tokio::net::UdpSocket::bind(a).await {
                Ok(udp) => {
                    let r = relay.clone();
                    tokio::spawn(async move { r.serve_udp(udp).await });
                }
                Err(e) => log::warn!("no direct jams on {a}: UDP is not available ({e})"),
            }
        }
        let r = relay.clone();
        tokio::spawn(async move { r.serve(listener).await });
        bound += 1;
    }
    if bound == 0 {
        return std::process::ExitCode::FAILURE;
    }
    let r = relay.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(600));
        tick.tick().await;
        loop {
            tick.tick().await;
            let (rooms, connections) = r.stats();
            log::info!("rooms={rooms} connections={connections}");
        }
    });
    shutdown().await;
    log::info!("stopping");
    std::process::ExitCode::SUCCESS
}

/// Waits for Ctrl-C, or SIGTERM where there is one.
async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
                return;
            }
            Err(e) => log::warn!("cannot watch for SIGTERM: {e}"),
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use jam_proto::relay::Limits;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn defaults_listen_on_7743() {
        let a = parse(&[]).unwrap();
        assert_eq!(a.listen, vec!["[::]:7743".parse::<std::net::SocketAddr>().unwrap()]);
        assert_eq!(a.limits, Limits::default());
        assert!(a.default_listen);
    }

    #[test]
    fn several_listen_addresses_and_limits() {
        let a = parse(&["--listen", "127.0.0.1:9000", "--listen", "[::1]:9001", "--max-members", "4", "--max-rooms", "10", "--max-per-ip", "3"]).unwrap();
        assert_eq!(a.listen, vec!["127.0.0.1:9000".parse::<std::net::SocketAddr>().unwrap(), "[::1]:9001".parse().unwrap()]);
        assert_eq!(a.limits, Limits { max_members: 4, max_rooms: 10, max_per_ip: 3, ..Limits::default() });
        assert!(!a.default_listen);
    }

    #[test]
    fn bad_input_is_an_error() {
        assert!(parse(&["--max-rooms", "x"]).is_err());
        assert!(parse(&["--max-rooms"]).is_err());
        assert!(parse(&["--max-members", "0"]).is_err());
        assert!(parse(&["--listen", "nowhere"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
    }
}
