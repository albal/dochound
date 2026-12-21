//! The extraction pipeline: turns a Blob's bytes into text.
//!
//! Only native PDF text (`pdftotext`) exists so far. OCR of scanned PDFs and
//! images (ticket #3) plugs in as further [`Extractor`]s behind [`Pipeline`].

use std::path::Path;
use std::process::Command;

/// The text of a Blob and how it was obtained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extraction {
    pub text: String,
    /// Stored on the Blob and shown on result cards, e.g. `pdftotext`.
    pub method: String,
}

/// Something that can extract text from a file.
pub trait Extractor: Send + Sync {
    /// Extracts the text of `file`. `mime` is the type the add-on reported,
    /// which may be empty or wrong; sniff the bytes where it matters.
    fn extract(&self, file: &Path, mime: &str) -> Result<Extraction, String>;
}

/// The default pipeline: picks an extractor by sniffing the file.
pub struct Pipeline {
    pdf: Box<dyn Extractor>,
}

impl Default for Pipeline {
    fn default() -> Self {
        Pipeline {
            pdf: Box::new(PdfText),
        }
    }
}

impl Extractor for Pipeline {
    fn extract(&self, file: &Path, mime: &str) -> Result<Extraction, String> {
        let mut magic = [0u8; 5];
        let n = {
            use std::io::Read;
            let mut f = std::fs::File::open(file).map_err(|e| e.to_string())?;
            f.read(&mut magic).map_err(|e| e.to_string())?
        };
        if &magic[..n] == b"%PDF-" {
            self.pdf.extract(file, mime)
        } else {
            Err(format!("no extractor for this file type ({mime})"))
        }
    }
}

/// Text a PDF already contains, via poppler's `pdftotext`.
pub struct PdfText;

impl Extractor for PdfText {
    fn extract(&self, file: &Path, _mime: &str) -> Result<Extraction, String> {
        let out = Command::new("pdftotext")
            .args(["-enc", "UTF-8", "-q"])
            .arg(file)
            .arg("-")
            .output()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => {
                    "pdftotext is not installed (install poppler-utils)".to_string()
                }
                _ => format!("could not run pdftotext: {e}"),
            })?;
        if !out.status.success() {
            return Err(format!(
                "pdftotext failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(Extraction {
            text: String::from_utf8_lossy(&out.stdout).into_owned(),
            method: "pdftotext".into(),
        })
    }
}
