//! `dochound-daemon`: serves the Index on the per-user Unix socket.
//!
//! Normally started by the shim (detached in its own session). It can also be
//! run by hand, or by an optional systemd user service.

use std::process::ExitCode;
use std::sync::Arc;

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
    let server = match Server::bind(&paths) {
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
    // TODO(#5): exit once the Job queue is empty and no client is connected.
    if let Err(e) = server.run(daemon) {
        eprintln!("dochound-daemon: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
