//! Where the Index, the staging files and the socket live.
//!
//! One Index per OS user under `$XDG_DATA_HOME/dochound` (default
//! `~/.local/share/dochound`). On macOS, used only for development, the
//! default is `~/Library/Application Support/dochound` unless
//! `$XDG_DATA_HOME` is set.

use std::env;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Holds the Index database and the lock file.
    pub data_dir: PathBuf,
    /// Holds `0600` staging files written by the shim.
    pub staging_dir: PathBuf,
    /// The daemon's `0600` Unix socket.
    pub socket: PathBuf,
}

impl Paths {
    /// Paths rooted at `data_dir`, with the socket inside it.
    pub fn in_dir(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Paths {
            staging_dir: data_dir.join("staging"),
            socket: data_dir.join("daemon.sock"),
            data_dir,
        }
    }

    /// The paths for the current OS user.
    ///
    /// The socket goes in `$XDG_RUNTIME_DIR/dochound/` when that is set
    /// (it is per-user and `0700`), otherwise in the data directory.
    pub fn for_current_user() -> Option<Self> {
        let mut paths = Paths::in_dir(data_dir()?);
        if let Some(runtime) = non_empty_env("XDG_RUNTIME_DIR") {
            paths.socket = PathBuf::from(runtime).join("dochound").join("daemon.sock");
        }
        Some(paths)
    }
}

/// Creates `dir` (and parents) with mode `0700`, private to the user.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

fn data_dir() -> Option<PathBuf> {
    if let Some(xdg) = non_empty_env("XDG_DATA_HOME") {
        return Some(PathBuf::from(xdg).join("dochound"));
    }
    let home = PathBuf::from(non_empty_env("HOME")?);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Application Support/dochound"))
    } else {
        Some(home.join(".local/share/dochound"))
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.is_empty())
}
