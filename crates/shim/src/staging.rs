//! Writes Upload Blob chunks to `0600` staging files.
//!
//! The daemon deletes a staging file once its Job has run. Uploads the
//! add-on never finished are deleted when the shim exits, and a finished
//! one the daemon could not be given is deleted at once.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use dochound_protocol::UploadChunk;

struct Upload {
    file: File,
    name: String,
    next_offset: u64,
}

pub struct Uploads {
    dir: PathBuf,
    open: HashMap<String, Upload>,
    counter: u64,
}

impl Uploads {
    pub fn new(dir: &Path) -> io::Result<Self> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        Ok(Uploads { dir: dir.to_path_buf(), open: HashMap::new(), counter: 0 })
    }

    /// Appends one chunk. Returns the staging file name once the upload is
    /// complete, ready for the daemon.
    pub fn write(&mut self, chunk: &UploadChunk) -> io::Result<Option<String>> {
        let invalid = |msg: String| io::Error::new(io::ErrorKind::InvalidInput, msg);
        let is_hash = chunk.hash.len() == 64 && chunk.hash.bytes().all(|b| b.is_ascii_hexdigit());
        if !is_hash {
            return Err(invalid("hash must be a hex SHA-256".into()));
        }
        let bytes = STANDARD.decode(&chunk.data).map_err(|e| invalid(format!("bad base64: {e}")))?;

        if chunk.offset == 0 {
            // A fresh start replaces any earlier, unfinished upload of this Blob.
            self.discard(&chunk.hash);
            let upload = self.create()?;
            self.open.insert(chunk.hash.clone(), upload);
        }
        let Some(upload) = self.open.get_mut(&chunk.hash) else {
            return Err(invalid("chunk for an upload that was never started".into()));
        };
        if chunk.offset != upload.next_offset {
            let expected = upload.next_offset;
            self.discard(&chunk.hash);
            return Err(invalid(format!(
                "chunk at offset {} but expected {expected}; upload abandoned",
                chunk.offset
            )));
        }
        if let Err(e) = upload.file.write_all(&bytes) {
            self.discard(&chunk.hash);
            return Err(e);
        }
        upload.next_offset += bytes.len() as u64;

        if !chunk.done {
            return Ok(None);
        }
        let upload = self.open.remove(&chunk.hash).expect("present above");
        upload.file.sync_all()?;
        Ok(Some(upload.name))
    }

    /// Deletes the staging file of a finished upload the daemon never took.
    pub fn delete_finished(&self, name: &str) {
        let _ = fs::remove_file(self.dir.join(name));
    }

    fn create(&mut self) -> io::Result<Upload> {
        self.counter += 1;
        let name = format!("upload-{}-{}", std::process::id(), self.counter);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.dir.join(&name))?;
        Ok(Upload { file, name, next_offset: 0 })
    }

    fn discard(&mut self, hash: &str) {
        if let Some(upload) = self.open.remove(hash) {
            let _ = fs::remove_file(self.dir.join(upload.name));
        }
    }
}

impl Drop for Uploads {
    fn drop(&mut self) {
        let hashes: Vec<String> = self.open.keys().cloned().collect();
        for hash in hashes {
            self.discard(&hash);
        }
    }
}
