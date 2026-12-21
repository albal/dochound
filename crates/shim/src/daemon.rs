//! Connects to the daemon, starting it first if none is running.

use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use dochound_protocol::paths::Paths;

const START_TIMEOUT: Duration = Duration::from_secs(5);

pub fn connect_or_start(paths: &Paths) -> io::Result<UnixStream> {
    if let Ok(stream) = UnixStream::connect(&paths.socket) {
        return Ok(stream);
    }
    start(paths)?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match UnixStream::connect(&paths.socket) {
            Ok(stream) => return Ok(stream),
            Err(e) if Instant::now() >= deadline => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("daemon did not start listening on {}: {e}", paths.socket.display()),
                ));
            }
            Err(_) => sleep(Duration::from_millis(50)),
        }
    }
}

/// Starts the daemon in its own session, so that it survives Thunderbird
/// closing the shim (which signals the shim's whole process group).
fn start(paths: &Paths) -> io::Result<()> {
    let exe = daemon_path()?;
    create_data_dir(paths)?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(paths.data_dir.join("daemon.log"))?;
    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(log);
    // SAFETY: setsid is async-signal-safe and touches no shared state.
    unsafe {
        cmd.pre_exec(|| {
            nix::unistd::setsid().map_err(io::Error::from)?;
            Ok(())
        });
    }
    cmd.spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("cannot start {}: {e}", exe.display())))?;
    Ok(())
}

/// `$DOCHOUND_DAEMON`, or `dochound-daemon` next to the shim.
fn daemon_path() -> io::Result<PathBuf> {
    if let Some(p) = std::env::var_os("DOCHOUND_DAEMON") {
        return Ok(PathBuf::from(p));
    }
    let shim = std::env::current_exe()?;
    Ok(shim.with_file_name("dochound-daemon"))
}

fn create_data_dir(paths: &Paths) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&paths.data_dir)
}
