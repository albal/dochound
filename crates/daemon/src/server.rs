//! Serves the request protocol on a `0600` Unix socket. Nothing listens on
//! the network.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::thread;

use dochound_protocol::framing::{read_message, write_json};
use dochound_protocol::paths::Paths;
use dochound_protocol::{Envelope, ErrorCode, Reply, Request};
use nix::fcntl::{Flock, FlockArg};
use nix::sys::stat::{umask, Mode};

use crate::{create_private_dir, Daemon};

/// A bound socket, held together with the single-instance lock.
pub struct Server {
    listener: UnixListener,
    _lock: Flock<File>,
}

impl Server {
    /// Takes the single-instance lock and binds the socket.
    ///
    /// Fails with `WouldBlock` if another daemon holds the lock.
    pub fn bind(paths: &Paths) -> io::Result<Self> {
        create_private_dir(&paths.data_dir)?;
        if let Some(parent) = paths.socket.parent() {
            create_private_dir(parent)?;
        }
        let lock_file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(paths.data_dir.join("daemon.lock"))?;
        let lock = Flock::lock(lock_file, FlockArg::LockExclusiveNonblock)
            .map_err(|(_, errno)| io::Error::from(errno))?;

        // We hold the lock, so any socket file left behind is stale.
        match fs::remove_file(&paths.socket) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        // Bind under a 077 umask so the socket is never reachable by others.
        let old = umask(Mode::from_bits_truncate(0o077));
        let bound = UnixListener::bind(&paths.socket);
        umask(old);
        let listener = bound?;
        fs::set_permissions(&paths.socket, fs::Permissions::from_mode(0o600))?;
        Ok(Server { listener, _lock: lock })
    }

    /// Accepts connections until the listener fails, one thread per client.
    pub fn run(self, daemon: Arc<Daemon>) -> io::Result<()> {
        for stream in self.listener.incoming() {
            let stream = stream?;
            let daemon = Arc::clone(&daemon);
            thread::spawn(move || {
                if let Err(e) = serve_client(&daemon, stream) {
                    eprintln!("dochound-daemon: client error: {e}");
                }
            });
        }
        Ok(())
    }
}

fn serve_client(daemon: &Daemon, stream: UnixStream) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = BufWriter::new(stream);
    while let Some(body) = read_message(&mut reader)? {
        let reply = match serde_json::from_slice::<Envelope<Request>>(&body) {
            Ok(req) => Envelope { id: req.id, body: daemon.handle(req.body) },
            Err(e) => Envelope {
                id: request_id(&body),
                body: Reply::error(ErrorCode::BadRequest, format!("invalid request: {e}")),
            },
        };
        write_json(&mut writer, &reply)?;
    }
    Ok(())
}

/// The `id` of a request that otherwise failed to parse, or 0.
pub fn request_id(body: &[u8]) -> u64 {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("id")?.as_u64())
        .unwrap_or(0)
}
