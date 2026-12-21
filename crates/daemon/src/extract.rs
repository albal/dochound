//! The extraction pipeline: turns a Blob's bytes into text.
//!
//! [`Pipeline`] sniffs the file and picks a route:
//!
//! - a PDF whose own text is dense enough is read with `pdftotext`;
//! - any other PDF is OCR'd with `ocrmypdf --skip-text` (or `--force-ocr`),
//!   then its output is read with `pdftotext`, so pages that already had text
//!   are kept (`--sidecar` would leave them out);
//! - PNG, JPEG, WebP and TIFF images go through `tesseract`.
//!
//! The type comes from the bytes, not the name. A PDF's `%PDF-` header may
//! come anywhere in its first 1024 bytes, as PDF readers accept; the bytes
//! before it are left out of a copy that the tools read. A file that is
//! neither is refused. An [`ExtractError`] says whether retrying could ever
//! help: not for a file that isn't a PDF or image, an empty one, a
//! password-protected or damaged PDF, or an image that can't be decoded.
//!
//! Every tool runs at low priority (`nice`, plus `ionice` where it exists) in
//! its own process group, and the whole Job is bounded by
//! [`ExtractOptions::timeout`]: on expiry the group is killed. ocrmypdf's own
//! `--tesseract-timeout` is per page and doesn't fail the run, so it can't do
//! this. OCR also refuses PDFs over [`ExtractOptions::page_cap`] pages.

use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;

/// The text of a Blob and how it was obtained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extraction {
    pub text: String,
    /// Stored on the Blob and shown on result cards: `pdftotext`, `ocrmypdf`
    /// or `tesseract`.
    pub method: String,
    /// OCR languages used, such as `eng+deu`. `None` when no OCR ran.
    pub language: Option<String>,
}

/// Why a Job's extraction failed, for the user, and whether it is
/// `permanent`: the same bytes can never be extracted, so retrying is
/// pointless. A missing tool, a timeout or the OCR page cap are not
/// permanent: installing the tool or changing a setting can fix them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractError {
    pub message: String,
    pub permanent: bool,
}

impl ExtractError {
    /// A failure no retry can fix.
    pub fn permanent(message: impl Into<String>) -> Self {
        ExtractError { message: message.into(), permanent: true }
    }
}

/// Any other error is worth retrying.
impl From<String> for ExtractError {
    fn from(message: String) -> Self {
        ExtractError { message, permanent: false }
    }
}

impl From<&str> for ExtractError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// How one Job should extract, taken from the daemon's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractOptions {
    /// Tesseract language codes, such as `eng` and `deu`.
    pub languages: Vec<String>,
    /// A PDF with fewer non-whitespace characters per page than this is OCR'd.
    pub density_threshold: u32,
    /// The whole Job, every tool included, must finish within this.
    pub timeout: Duration,
    /// PDFs with more pages than this are not OCR'd.
    pub page_cap: u32,
    /// OCR every page, ignoring any text the PDF has (`--force-ocr`).
    pub force_ocr: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        ExtractOptions {
            languages: vec!["eng".into()],
            density_threshold: 50,
            timeout: Duration::from_secs(600),
            page_cap: 200,
            force_ocr: false,
        }
    }
}

/// Something that can extract text from a file.
pub trait Extractor: Send + Sync {
    /// Extracts the text of `file`. `mime` is the type the add-on reported,
    /// which may be empty or wrong; sniff the bytes where it matters.
    fn extract(&self, file: &Path, mime: &str, opts: &ExtractOptions)
        -> Result<Extraction, ExtractError>;
}

/// The default pipeline, running the external tools.
pub struct Pipeline {
    /// Where tools are looked up, in `PATH` form. Children get it as `PATH`
    /// too, so ocrmypdf finds the same `tesseract` and `gs`.
    path: OsString,
}

impl Default for Pipeline {
    /// Finds tools on the daemon's `PATH`.
    fn default() -> Self {
        Pipeline::with_path(std::env::var_os("PATH").unwrap_or_default())
    }
}

impl Pipeline {
    /// A pipeline that finds its tools only in `path` (`PATH` syntax).
    pub fn with_path(path: impl Into<OsString>) -> Self {
        Pipeline { path: path.into() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A PDF whose `%PDF-` header starts `offset` bytes in.
    Pdf { offset: u64 },
    Image,
}

/// How far into a file a PDF's header may start: PDF readers look this far.
const PDF_HEADER_WINDOW: u64 = 1024;

/// Whether the file is an image (PNG, JPEG, WebP or TIFF) by its bytes.
pub fn is_image(file: &Path) -> bool {
    matches!(sniff(file), Ok(Some(Kind::Image)))
}

fn sniff(file: &Path) -> Result<Option<Kind>, String> {
    let mut head = Vec::new();
    File::open(file)
        .and_then(|f| f.take(PDF_HEADER_WINDOW).read_to_end(&mut head))
        .map_err(|e| e.to_string())?;
    let m = &head[..];
    Ok(if m.starts_with(b"%PDF-") {
        Some(Kind::Pdf { offset: 0 })
    } else if m.starts_with(b"\x89PNG\r\n\x1a\n")
        || m.starts_with(b"\xff\xd8\xff")
        || m.starts_with(b"II*\0")
        || m.starts_with(b"MM\0*")
        || (m.len() >= 12 && &m[..4] == b"RIFF" && &m[8..12] == b"WEBP")
    {
        Some(Kind::Image)
    } else {
        m.windows(5).position(|w| w == b"%PDF-").map(|i| Kind::Pdf { offset: i as u64 })
    })
}

/// Each Job's work folder, in the staging directory, is named with this
/// prefix, so a daemon starting up can delete any left over.
pub const WORK_DIR_PREFIX: &str = "job-";

impl Extractor for Pipeline {
    fn extract(&self, file: &Path, mime: &str, opts: &ExtractOptions) -> Result<Extraction, ExtractError> {
        let kind = match sniff(file)? {
            Some(kind) => kind,
            None if std::fs::metadata(file).is_ok_and(|m| m.len() == 0) => {
                return Err(ExtractError::permanent("the attachment is empty"));
            }
            None => {
                return Err(ExtractError::permanent(format!(
                    "not a PDF or image: its bytes are neither, whatever its name or type ({mime}) says"
                )));
            }
        };
        // Tool output goes to files beside the staged Blob (a private
        // directory) and is deleted with this directory.
        let parent = file.parent().unwrap_or(Path::new("."));
        let work = tempfile::Builder::new()
            .prefix(WORK_DIR_PREFIX)
            .tempdir_in(parent)
            .map_err(|e| format!("cannot create a work directory: {e}"))?;
        let job = Job {
            tools: self,
            work: work.path(),
            deadline: Instant::now() + opts.timeout,
            timeout: opts.timeout,
        };
        match kind {
            Kind::Pdf { offset: 0 } => job.pdf(file, opts),
            Kind::Pdf { offset } => job.pdf(&job.copy_from_header(file, offset)?, opts),
            Kind::Image => job.image(file, opts),
        }
    }
}

/// One extraction in progress.
struct Job<'a> {
    tools: &'a Pipeline,
    work: &'a Path,
    deadline: Instant,
    timeout: Duration,
}

impl Job<'_> {
    /// A copy of a PDF without the `offset` bytes before its header, in the
    /// work folder, for tools that expect the header first.
    fn copy_from_header(&self, file: &Path, offset: u64) -> Result<PathBuf, String> {
        let copy = self.work.join("from-header.pdf");
        let mut source = File::open(file).map_err(|e| e.to_string())?;
        source.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        let mut target = File::create(&copy).map_err(|e| e.to_string())?;
        std::io::copy(&mut source, &mut target).map_err(|e| format!("cannot copy the PDF: {e}"))?;
        Ok(copy)
    }

    fn pdf(&self, file: &Path, opts: &ExtractOptions) -> Result<Extraction, ExtractError> {
        let pages = self.page_count(file)?;
        if !opts.force_ocr {
            let text = self.pdftotext(file)?;
            let chars = text.chars().filter(|c| !c.is_whitespace()).count() as u64;
            if chars >= u64::from(opts.density_threshold) * u64::from(pages.max(1)) {
                return Ok(Extraction { text, method: "pdftotext".into(), language: None });
            }
        }
        if pages > opts.page_cap {
            return Err(format!(
                "the PDF has {pages} pages, more than the OCR page cap of {}",
                opts.page_cap
            )
            .into());
        }
        let ocrmypdf = self.require("ocrmypdf", "install the ocrmypdf package")?;
        self.require("tesseract", "install tesseract-ocr")?;
        self.require("gs", "install Ghostscript (the ghostscript package)")?;
        let languages = opts.languages.join("+");
        let output = self.work.join("ocr.pdf");
        let mut cmd = self.command(&ocrmypdf);
        cmd.args(["-q", if opts.force_ocr { "--force-ocr" } else { "--skip-text" }])
            .args(["--output-type", "pdf", "--jobs", "1", "--language", &languages])
            .arg(file)
            .arg(&output);
        let run = self.run("ocrmypdf", cmd)?;
        if !run.status.success() {
            let error = failure("ocrmypdf", &run, ocrmypdf_hint(run.status));
            // 2: the input is damaged; 8: it is encrypted.
            return Err(match run.status.code() {
                Some(2 | 8) => ExtractError::permanent(error),
                _ => error.into(),
            });
        }
        let text = self.pdftotext(&output)?;
        Ok(Extraction { text, method: "ocrmypdf".into(), language: Some(languages) })
    }

    fn image(&self, file: &Path, opts: &ExtractOptions) -> Result<Extraction, ExtractError> {
        let tesseract = self.require("tesseract", "install tesseract-ocr")?;
        let languages = opts.languages.join("+");
        let mut cmd = self.command(&tesseract);
        cmd.arg(file).arg("-").args(["-l", &languages]);
        let run = self.run("tesseract", cmd)?;
        if !run.status.success() {
            // Leptonica could not decode the image: no retry will. Other
            // failures, such as missing language data, can be fixed.
            if run.stderr.contains("pix not read") {
                return Err(ExtractError::permanent(failure("tesseract", &run, "the image is damaged")));
            }
            return Err(failure("tesseract", &run, "").into());
        }
        Ok(Extraction { text: run.stdout, method: "tesseract".into(), language: Some(languages) })
    }

    fn page_count(&self, file: &Path) -> Result<u32, ExtractError> {
        let pdfinfo = self.require("pdfinfo", "install poppler-utils")?;
        let mut cmd = self.command(&pdfinfo);
        cmd.arg(file);
        let run = self.run("pdfinfo", cmd)?;
        if !run.status.success() {
            return Err(unreadable_pdf("pdfinfo", &run));
        }
        run.stdout
            .lines()
            .find_map(|l| l.strip_prefix("Pages:"))
            .and_then(|n| n.trim().parse().ok())
            .ok_or_else(|| "pdfinfo did not report a page count".into())
    }

    fn pdftotext(&self, file: &Path) -> Result<String, ExtractError> {
        let pdftotext = self.require("pdftotext", "install poppler-utils")?;
        let mut cmd = self.command(&pdftotext);
        cmd.args(["-enc", "UTF-8", "-q"]).arg(file).arg("-");
        let run = self.run("pdftotext", cmd)?;
        if !run.status.success() {
            return Err(unreadable_pdf("pdftotext", &run));
        }
        Ok(run.stdout)
    }

    /// Finds `tool` or fails with an error naming it.
    fn require(&self, tool: &str, hint: &str) -> Result<PathBuf, String> {
        self.find(tool).ok_or_else(|| format!("{tool} is not installed ({hint})"))
    }

    fn find(&self, tool: &str) -> Option<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        std::env::split_paths(&self.tools.path)
            .map(|dir| dir.join(tool))
            .find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
    }

    /// A command for `program` at low priority, in its own process group.
    fn command(&self, program: &Path) -> Command {
        let mut wrappers: Vec<OsString> = Vec::new();
        if let Some(ionice) = self.find("ionice") {
            wrappers.extend([ionice.into(), "-c".into(), "3".into()]);
        }
        if let Some(nice) = self.find("nice") {
            wrappers.extend([nice.into(), "-n".into(), "19".into()]);
        }
        wrappers.push(program.into());
        let mut cmd = Command::new(&wrappers[0]);
        cmd.args(&wrappers[1..])
            .env("PATH", &self.tools.path)
            // Stop tesseract's OpenMP from taking every core.
            .env("OMP_THREAD_LIMIT", "1")
            .stdin(Stdio::null())
            .process_group(0);
        cmd
    }

    /// Runs `cmd` to completion, or kills its process group at the deadline.
    fn run(&self, tool: &str, mut cmd: Command) -> Result<Run, String> {
        let out_path = self.work.join(format!("{tool}.out"));
        let err_path = self.work.join(format!("{tool}.err"));
        let out = File::create(&out_path).map_err(|e| e.to_string())?;
        let err = File::create(&err_path).map_err(|e| e.to_string())?;
        let mut child = cmd
            .stdout(out)
            .stderr(err)
            .spawn()
            .map_err(|e| format!("could not run {tool}: {e}"))?;
        let status = self.wait(tool, &mut child)?;
        Ok(Run {
            status,
            stdout: read_lossy(&out_path),
            stderr: read_lossy(&err_path),
        })
    }

    fn wait(&self, tool: &str, child: &mut Child) -> Result<ExitStatus, String> {
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                return Ok(status);
            }
            if Instant::now() >= self.deadline {
                kill_group(child);
                return Err(format!(
                    "timed out after {} s (the Job timeout) while running {tool}",
                    self.timeout.as_secs()
                ));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Stops a child's whole process group: SIGTERM, then SIGKILL if it lingers.
fn kill_group(child: &mut Child) {
    let group = Pid::from_raw(child.id() as i32);
    let _ = killpg(group, Signal::SIGTERM);
    let grace = Instant::now() + Duration::from_secs(2);
    while Instant::now() < grace {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    // Workers can outlive the leader, so the group is always killed.
    let _ = killpg(group, Signal::SIGKILL);
    let _ = child.wait();
}

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

fn read_lossy(path: &Path) -> String {
    std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// An error for a tool that exited unsuccessfully, with the gist of its
/// stderr: the first lines usually say what's wrong, the last lines of a
/// traceback say where.
fn failure(tool: &str, run: &Run, hint: &str) -> String {
    let lines: Vec<&str> = run.stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = if lines.len() <= 6 {
        lines.join(" / ")
    } else {
        format!("{} / … / {}", lines[..3].join(" / "), lines[lines.len() - 3..].join(" / "))
    };
    let mut msg = format!("{tool} failed ({})", run.status);
    if !hint.is_empty() {
        msg += &format!(": {hint}");
    }
    if !tail.is_empty() {
        msg += &format!(": {}", tail.trim());
    }
    msg
}

/// A poppler tool could not open the PDF: it is password-protected, or
/// damaged. Either way the same bytes will never open.
fn unreadable_pdf(tool: &str, run: &Run) -> ExtractError {
    if run.stderr.contains("Incorrect password") {
        return ExtractError::permanent("the PDF is password-protected");
    }
    ExtractError::permanent(failure(tool, run, "the PDF is damaged or not a PDF"))
}

/// Explains ocrmypdf's documented exit codes.
fn ocrmypdf_hint(status: ExitStatus) -> &'static str {
    match status.code() {
        Some(2) => "the file is damaged or not a PDF",
        Some(3) => "a tool or language it needs is missing",
        Some(6) => "the PDF already has text",
        Some(8) => "the PDF is encrypted",
        _ => "",
    }
}
