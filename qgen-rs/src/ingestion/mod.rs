pub mod markdown;
pub mod pdf;
pub mod splitter;

use std::fs::OpenOptions;
use std::io::Read;
use std::path::Path;

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::error::{QgenError, Result};
use crate::llm::VisionOcr;
use crate::schemas::document::ChapterDoc;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PdfExtractOptions {
    pub pages: Option<String>,
    pub chapter: Option<String>,
}

impl PdfExtractOptions {
    pub fn effective_source_hash(&self, file_sha256: &str) -> String {
        let pages = self.pages.as_deref().map(str::trim).unwrap_or("");
        let chapter = self.chapter.as_deref().map(str::trim).unwrap_or("");
        if pages.is_empty() && chapter.is_empty() {
            file_sha256.to_string()
        } else {
            sha256_hex(format!("{file_sha256}|chapter={chapter}|pages={pages}").as_bytes())
        }
    }
}

#[async_trait]
pub trait DocumentExtractor: Send + Sync {
    async fn extract(&self, path: &Path, chapter_id: &str) -> Result<ChapterDoc>;
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Stream-hash a bounded regular file without materializing multi-hundred-MB textbooks into RAM.
pub fn sha256_file_bounded(path: &Path, max_bytes: u64) -> Result<String> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(QgenError::Ingestion(format!(
            "Refusing non-regular file '{}'",
            path.display()
        )));
    }
    if meta.len() > max_bytes {
        return Err(QgenError::Ingestion(format!(
            "File '{}' ({} bytes) exceeds maximum allowed size ({max_bytes} bytes)",
            path.display(),
            meta.len()
        )));
    }
    let mut file = OpenOptions::new().read(true).open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > max_bytes {
            return Err(QgenError::Ingestion(format!(
                "File '{}' exceeded maximum allowed size ({max_bytes} bytes) while reading",
                path.display()
            )));
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Route chapter ingestion by file extension (`.md`, `.markdown`, `.txt`, `.pdf`).
pub async fn extract_chapter(
    path: &Path,
    chapter_id: &str,
    ocr_provider: Option<&dyn VisionOcr>,
) -> Result<ChapterDoc> {
    extract_chapter_with_options(
        path,
        chapter_id,
        ocr_provider,
        &PdfExtractOptions::default(),
    )
    .await
}

pub async fn extract_chapter_with_options(
    path: &Path,
    chapter_id: &str,
    ocr_provider: Option<&dyn VisionOcr>,
    pdf_opts: &PdfExtractOptions,
) -> Result<ChapterDoc> {
    if !path.exists() {
        return Err(QgenError::NotFound(format!(
            "Chapter file not found: {}",
            path.display()
        )));
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    match ext.as_str() {
        "md" | "markdown" => markdown::MarkdownExtractor.extract(path, chapter_id).await,
        "txt" | "text" => markdown::TextExtractor.extract(path, chapter_id).await,
        "pdf" => {
            pdf::PdfExtractor::new(ocr_provider)
                .extract_with_options(path, chapter_id, pdf_opts)
                .await
        }
        other => Err(QgenError::Unsupported(format!(
            "Unsupported chapter file extension '.{other}' (expected .md, .txt, or .pdf)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::ingestion::splitter::split_chapter_into_windows;

    #[tokio::test]
    async fn sample_chapter_ingestion_preserves_sections_tables_and_formulas() {
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_chapter.md");
        let doc = extract_chapter(&fixture, "thermo_01", None).await.unwrap();

        assert_eq!(doc.chapter_id, "thermo_01");
        assert!(doc.title.contains("Chemical Thermodynamics"));
        assert!(
            doc.sections.len() >= 4,
            "expected >= 4 sections, got {}",
            doc.sections.len()
        );
        assert_eq!(doc.tables.len(), 2);
        assert_eq!(doc.tables[0].headers.len(), 5);
        assert_eq!(doc.tables[0].rows.len(), 6);
        assert!(doc.tables[0].units_note.is_some());
        assert!(doc.formulas.iter().any(|f| f.latex.contains(r"\Delta G")));

        let windows = split_chapter_into_windows(&doc, 450);
        assert!(
            windows.len() >= 2,
            "expected multiple windows with tight budget"
        );
        let all_tables: usize = windows.iter().map(|w| w.tables.len()).sum();
        assert!(all_tables >= 2);
    }
}
