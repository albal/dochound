//! `dochound-shim`: the registered Native Messaging host.
//!
//! Thunderbird starts it as `dochound-shim <manifest-path> <extension-id>`.
//! It refuses any caller but the DocHound add-on, starts the daemon if none
//! is running, writes Upload Blob chunks to `0600` staging files, and relays
//! every other request to the daemon's socket unchanged.

use std::io::{self, BufReader, BufWriter};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use dochound_protocol::framing::{read_message, write_message, MAX_TO_ADDON};
use dochound_protocol::paths::Paths;
use dochound_protocol::{Envelope, ErrorCode, Reply, Request, UploadBlob, UploadChunk, ADDON_ID};

mod daemon;
mod staging;

use staging::Uploads;

fn main() -> ExitCode {
    let caller = std::env::args().nth(2).unwrap_or_default();
    if caller != ADDON_ID {
        eprintln!("dochound-shim: refusing caller {caller:?}; only {ADDON_ID} may connect");
        return ExitCode::FAILURE;
    }
    let Some(paths) = Paths::for_current_user() else {
        eprintln!("dochound-shim: cannot work out the data directory (set HOME or XDG_DATA_HOME)");
        return ExitCode::FAILURE;
    };
    match run(&paths) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dochound-shim: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(paths: &Paths) -> io::Result<()> {
    let mut stdin = BufReader::new(io::stdin().lock());
    let mut stdout = BufWriter::new(io::stdout().lock());
    let mut uploads = Uploads::new(&paths.staging_dir)?;
    let mut relay = Relay { paths, stream: None };

    // Stdin closes when Thunderbird disconnects; the daemon carries on.
    while let Some(body) = read_message(&mut stdin)? {
        let id = request_id(&body);
        let reply = match parse_chunk(&body) {
            Some(Ok(chunk)) => match uploads.write(&chunk) {
                Ok(None) => to_json(&Envelope { id, body: Reply::ChunkStored }),
                Ok(Some(staging)) => {
                    let request = Envelope {
                        id,
                        body: Request::UploadBlob(UploadBlob {
                            hash: chunk.hash,
                            mime: chunk.mime,
                            staging: staging.clone(),
                            force_ocr: chunk.force_ocr,
                            embed_only: chunk.embed_only,
                        }),
                    };
                    relay.deliver(&to_json(&request)).unwrap_or_else(|| {
                        // No daemon will ever delete it, so no plaintext copy is left.
                        uploads.delete_finished(&staging);
                        unavailable(id)
                    })
                }
                Err(e) => error(id, ErrorCode::BadRequest, e.to_string()),
            },
            Some(Err(e)) => error(id, ErrorCode::BadRequest, format!("invalid upload chunk: {e}")),
            None => relay.send(&body),
        };
        let reply = if reply.len() > MAX_TO_ADDON {
            error(id, ErrorCode::Internal, "reply too large for Native Messaging")
        } else {
            reply
        };
        write_message(&mut stdout, &reply)?;
    }
    Ok(())
}

/// The connection to the daemon, opened (and the daemon started) lazily.
struct Relay<'a> {
    paths: &'a Paths,
    stream: Option<UnixStream>,
}

impl Relay<'_> {
    /// Sends one request and returns the daemon's reply, or an error reply
    /// if the daemon is not available.
    fn send(&mut self, body: &[u8]) -> Vec<u8> {
        self.deliver(body).unwrap_or_else(|| unavailable(request_id(body)))
    }

    /// Sends one request and returns the daemon's reply, reconnecting once
    /// if the daemon went away. `None` if it could not be reached.
    fn deliver(&mut self, body: &[u8]) -> Option<Vec<u8>> {
        for _attempt in 0..2 {
            match self.try_send(body) {
                Ok(reply) => return Some(reply),
                Err(e) => {
                    self.stream = None;
                    eprintln!("dochound-shim: daemon connection failed: {e}");
                }
            }
        }
        None
    }

    fn try_send(&mut self, body: &[u8]) -> io::Result<Vec<u8>> {
        if self.stream.is_none() {
            self.stream = Some(daemon::connect_or_start(self.paths)?);
        }
        let stream = self.stream.as_mut().expect("connected above");
        write_message(stream, body)?;
        read_message(stream)?.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
    }
}

/// `Some` when the message is an Upload Blob chunk (it carries `data`).
fn parse_chunk(body: &[u8]) -> Option<serde_json::Result<UploadChunk>> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let is_chunk = value.get("op")?.as_str()? == "upload_blob" && value.get("data").is_some();
    is_chunk.then(|| serde_json::from_value(value))
}

fn request_id(body: &[u8]) -> u64 {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("id")?.as_u64())
        .unwrap_or(0)
}

fn unavailable(id: u64) -> Vec<u8> {
    error(id, ErrorCode::Unavailable, "the DocHound daemon is not available")
}

fn error(id: u64, code: ErrorCode, message: impl Into<String>) -> Vec<u8> {
    to_json(&Envelope { id, body: Reply::error(code, message) })
}

fn to_json(value: &impl serde::Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("protocol types always serialise")
}
