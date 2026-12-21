//! Serves the request protocol on a `0600` Unix socket. Nothing listens on
//! the network.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use dochound_protocol::framing::{read_message, write_json};
use dochound_protocol::paths::Paths;
use dochound_protocol::{Envelope, ErrorCode, Reply, Request};
use nix::fcntl::{Flock, FlockArg};
use nix::sys::stat::{umask, Mode};

use crate::{create_private_dir, Daemon};

/// A bound socket, held together with the single-instance lock.
pub struct Server {
    listener: UnixListener,
    socket: PathBuf,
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
        Ok(Server { listener, socket: paths.socket.clone(), _lock: lock })
    }

    /// Accepts connections until the listener fails, one thread per client.
    pub fn run(self, daemon: Arc<Daemon>) -> io::Result<()> {
        accept(&self.listener, &daemon, &Arc::new(AtomicUsize::new(0)))
    }

    /// Serves clients until the daemon has been idle (see
    /// [`Daemon::is_idle`]) with no client connected for `grace`, then
    /// removes the socket and returns, releasing the single-instance lock.
    ///
    /// The daemon runs in its own session, so it outlives the shim:
    /// Thunderbird closing ends the shim's connection, and queued Jobs carry
    /// on until the queue is empty.
    pub fn run_until_idle(self, daemon: Arc<Daemon>, grace: Duration) -> io::Result<()> {
        let clients = Arc::new(AtomicUsize::new(0));
        let (failed_tx, failed) = mpsc::channel();
        {
            let (daemon, clients) = (Arc::clone(&daemon), Arc::clone(&clients));
            let listener = self.listener.try_clone()?;
            thread::spawn(move || {
                let _ = failed_tx.send(accept(&listener, &daemon, &clients));
            });
        }
        let poll = (grace / 4).clamp(Duration::from_millis(10), Duration::from_millis(500));
        let mut idle_since: Option<Instant> = None;
        loop {
            if let Ok(result) = failed.recv_timeout(poll) {
                return result;
            }
            if clients.load(Ordering::SeqCst) > 0 || !daemon.is_idle() {
                idle_since = None;
                continue;
            }
            let since = *idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= grace {
                // New connections now fail, so the shim starts a new daemon,
                // which waits for this one's lock.
                let _ = fs::remove_file(&self.socket);
                return Ok(());
            }
        }
    }
}

/// Accepts connections, one thread per client, counting those connected.
fn accept(listener: &UnixListener, daemon: &Arc<Daemon>, clients: &Arc<AtomicUsize>) -> io::Result<()> {
    for stream in listener.incoming() {
        let stream = stream?;
        clients.fetch_add(1, Ordering::SeqCst);
        let (daemon, clients) = (Arc::clone(daemon), Arc::clone(clients));
        thread::spawn(move || {
            if let Err(e) = serve_client(&daemon, stream) {
                eprintln!("dochound-daemon: client error: {e}");
            }
            clients.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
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
