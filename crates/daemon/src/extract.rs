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
//! Every tool runs at low priority (`nice`, plus `ionice` where it exists) in
//! its own process group, and the whole Job is bounded by
//! [`ExtractOptions::timeout`]: on expiry the group is killed. ocrmypdf's own
//! `--tesseract-timeout` is per page and doesn't fail the run, so it can't do
//! this. OCR also refuses PDFs over [`ExtractOptions::page_cap`] pages.

use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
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
        -> Result<Extraction, String>;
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
    Pdf,
    Image,
}

/// Whether the file is an image (PNG, JPEG, WebP or TIFF) by its bytes.
pub fn is_image(file: &Path) -> bool {
    matches!(sniff(file), Ok(Some(Kind::Image)))
}

fn sniff(file: &Path) -> Result<Option<Kind>, String> {
    let mut magic = [0u8; 12];
    let mut f = File::open(file).map_err(|e| e.to_string())?;
    let mut n = 0;
    while n < magic.len() {
        match f.read(&mut magic[n..]).map_err(|e| e.to_string())? {
            0 => break,
            k => n += k,
        }
    }
    let m = &magic[..n];
    Ok(if m.starts_with(b"%PDF-") {
        Some(Kind::Pdf)
    } else if m.starts_with(b"\x89PNG\r\n\x1a\n")
        || m.starts_with(b"\xff\xd8\xff")
        || m.starts_with(b"II*\0")
        || m.starts_with(b"MM\0*")
        || (m.len() == 12 && &m[..4] == b"RIFF" && &m[8..12] == b"WEBP")
    {
        Some(Kind::Image)
    } else {
        None
    })
}

/// Each Job's work folder, in the staging directory, is named with this
/// prefix, so a daemon starting up can delete any left over.
pub const WORK_DIR_PREFIX: &str = "job-";

impl Extractor for Pipeline {
    fn extract(&self, file: &Path, mime: &str, opts: &ExtractOptions) -> Result<Extraction, String> {
        let kind = sniff(file)?.ok_or_else(|| format!("no extractor for this file type ({mime})"))?;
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
            Kind::Pdf => job.pdf(file, opts),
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
    fn pdf(&self, file: &Path, opts: &ExtractOptions) -> Result<Extraction, String> {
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
            ));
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
            return Err(failure("ocrmypdf", &run, ocrmypdf_hint(run.status)));
        }
        let text = self.pdftotext(&output)?;
        Ok(Extraction { text, method: "ocrmypdf".into(), language: Some(languages) })
    }

    fn image(&self, file: &Path, opts: &ExtractOptions) -> Result<Extraction, String> {
        let tesseract = self.require("tesseract", "install tesseract-ocr")?;
        let languages = opts.languages.join("+");
        let mut cmd = self.command(&tesseract);
        cmd.arg(file).arg("-").args(["-l", &languages]);
        let run = self.run("tesseract", cmd)?;
        if !run.status.success() {
            return Err(failure("tesseract", &run, ""));
        }
        Ok(Extraction { text: run.stdout, method: "tesseract".into(), language: Some(languages) })
    }

    fn page_count(&self, file: &Path) -> Result<u32, String> {
        let pdfinfo = self.require("pdfinfo", "install poppler-utils")?;
        let mut cmd = self.command(&pdfinfo);
        cmd.arg(file);
        let run = self.run("pdfinfo", cmd)?;
        if !run.status.success() {
            return Err(failure("pdfinfo", &run, "the PDF is damaged or not a PDF"));
        }
        run.stdout
            .lines()
            .find_map(|l| l.strip_prefix("Pages:"))
            .and_then(|n| n.trim().parse().ok())
            .ok_or_else(|| "pdfinfo did not report a page count".to_string())
    }

    fn pdftotext(&self, file: &Path) -> Result<String, String> {
        let pdftotext = self.require("pdftotext", "install poppler-utils")?;
        let mut cmd = self.command(&pdftotext);
        cmd.args(["-enc", "UTF-8", "-q"]).arg(file).arg("-");
        let run = self.run("pdftotext", cmd)?;
        if !run.status.success() {
            return Err(failure("pdftotext", &run, "the PDF is damaged or not a PDF"));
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
