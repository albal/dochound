//! `dochound-daemon`: serves the Index on the per-user Unix socket.
//!
//! Normally started by the shim (detached in its own session). It can also be
//! run by hand, or by an optional systemd user service.
//!
//! It exits once no Job is extracting or waiting to start and no client has
//! been connected for [`IDLE_EXIT_AFTER`]. `--no-idle-exit` keeps it running,
//! for a systemd user service.

use std::process::ExitCode;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use dochound_daemon::server::Server;
use dochound_daemon::Daemon;
use dochound_protocol::paths::Paths;

fn main() -> ExitCode {
    // Everything the daemon creates (Index, logs) is private to the user.
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
    let Some(paths) = Paths::for_current_user() else {
        eprintln!("dochound-daemon: cannot work out the data directory (set HOME or XDG_DATA_HOME)");
        return ExitCode::FAILURE;
    };
    let stay = std::env::args().any(|a| a == "--no-idle-exit");
    let server = match bind(&paths) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            eprintln!("dochound-daemon: another daemon is already running");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("dochound-daemon: cannot bind {}: {e}", paths.socket.display());
            return ExitCode::FAILURE;
        }
    };
    let daemon = match Daemon::open(&paths) {
        Ok(d) => Arc::new(d),
        Err(e) => {
            eprintln!("dochound-daemon: cannot open the Index in {}: {e}", paths.data_dir.display());
            return ExitCode::FAILURE;
        }
    };
    eprintln!("dochound-daemon: listening on {}", paths.socket.display());
    let served = if stay { server.run(daemon) } else { server.run_until_idle(daemon, IDLE_EXIT_AFTER) };
    if let Err(e) = served {
        eprintln!("dochound-daemon: {e}");
        return ExitCode::FAILURE;
    }
    eprintln!("dochound-daemon: idle, exiting");
    ExitCode::SUCCESS
}

/// How long the daemon waits, idle and with no client, before exiting.
const IDLE_EXIT_AFTER: Duration = Duration::from_secs(30);

/// Binds the socket. A daemon that has just decided to exit may still hold
/// the lock for a moment, so wait briefly for it before giving up.
fn bind(paths: &Paths) -> std::io::Result<Server> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match Server::bind(paths) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                sleep(Duration::from_millis(50));
            }
            other => return other,
        }
    }
}
