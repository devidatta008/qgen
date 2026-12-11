use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use async_trait::async_trait;
use tracing::{info, warn};

use crate::error::{QgenError, Result};
use crate::ingestion::markdown::{normalize_plain_text_to_markdown, parse_markdown_str};
use crate::ingestion::{sha256_file_bounded, DocumentExtractor, PdfExtractOptions};
use crate::llm::VisionOcr;
use crate::schemas::document::ChapterDoc;
use crate::security::{
    set_private_dir_perms, strip_dangerous_control_chars, truncate_chars, MAX_PDF_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocEntry {
    pub level: usize,
    pub title: String,
    pub page: u32,
}

pub struct PdfExtractor<'a> {
    ocr_provider: Option<&'a dyn VisionOcr>,
}

impl<'a> PdfExtractor<'a> {
    pub fn new(ocr_provider: Option<&'a dyn VisionOcr>) -> Self {
        Self { ocr_provider }
    }

    pub async fn extract_with_options(
        &self,
        path: &Path,
        chapter_id: &str,
        opts: &PdfExtractOptions,
    ) -> Result<ChapterDoc> {
        let base_hash = sha256_file_bounded(path, MAX_PDF_BYTES)?;
        let source_hash = opts.effective_source_hash(&base_hash);
        let meta_len = std::fs::metadata(path)?.len();
        let path_owned = std::fs::canonicalize(path)?;
        let opts_owned = opts.clone();

        let (extracted, resolved_pages, resolved_chapter) = tokio::task::spawn_blocking(
            move || -> Result<(String, Option<Vec<u32>>, Option<String>)> {
                extract_pdf_sync(&path_owned, &opts_owned)
            },
        )
        .await
        .map_err(|e| QgenError::Ingestion(format!("PDF extraction join error: {e}")))??;

        let alpha_count = extracted.chars().filter(|c| c.is_alphanumeric()).count();

        let markdown = if meta_len > 2048 && alpha_count < 80 {
            warn!(
                path = %path.display(),
                alpha_count,
                "Low text density in PDF; attempting pdftoppm + Vision OCR fallback"
            );
            strip_dangerous_control_chars(
                &self.ocr_fallback(path, resolved_pages.as_deref()).await?,
            )
        } else {
            normalize_plain_text_to_markdown(&strip_dangerous_control_chars(&extracted))
        };

        let mut doc = parse_markdown_str(
            &markdown,
            chapter_id,
            &path.display().to_string(),
            &source_hash,
        );
        if let Some(ch_title) = resolved_chapter {
            if doc.title == chapter_id || doc.title == "Overview" || doc.title.trim().is_empty() {
                doc.title = ch_title;
            }
        }
        Ok(doc)
    }
}

#[async_trait]
impl DocumentExtractor for PdfExtractor<'_> {
    async fn extract(&self, path: &Path, chapter_id: &str) -> Result<ChapterDoc> {
        self.extract_with_options(path, chapter_id, &PdfExtractOptions::default())
            .await
    }
}

fn extract_pdf_sync(
    path: &Path,
    opts: &PdfExtractOptions,
) -> Result<(String, Option<Vec<u32>>, Option<String>)> {
    let has_chapter = opts
        .chapter
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_pages = opts.pages.as_deref().is_some_and(|s| !s.trim().is_empty());

    let mut resolved_title: Option<String> = None;
    let target_pages: Option<Vec<u32>> = if has_pages {
        let (total_pages, _) = inspect_pdf(path)?;
        let spec = opts.pages.as_deref().unwrap_or("");
        Some(parse_page_spec(spec, total_pages)?)
    } else if has_chapter {
        let (total_pages, toc) = inspect_pdf(path)?;
        let query = opts.chapter.as_deref().unwrap_or("");
        let (title, pages) = resolve_chapter_pages(query, &toc, total_pages)?;
        info!(
            chapter_query = query,
            matched_title = %title,
            start_page = pages.first().copied().unwrap_or(0),
            end_page = pages.last().copied().unwrap_or(0),
            "Resolved PDF chapter from outline"
        );
        resolved_title = Some(title);
        Some(pages)
    } else {
        None
    };

    // Fast path for full unfiltered PDFs: try pure-Rust pdf-extract inside catch_unwind first.
    if target_pages.is_none() {
        if let Some(text) = try_pdf_extract(path) {
            if text.chars().filter(|c| c.is_alphanumeric()).count() >= 80 {
                return Ok((text, None, None));
            }
        }
    }

    let ranges = target_pages.as_deref().map(contiguous_ranges);
    let min_expected_alnum = target_pages
        .as_ref()
        .map(|p| (p.len() * 10).clamp(1, 80))
        .unwrap_or(80);

    let mut best_text = String::new();

    if let Some(txt) = try_pdftotext(path, ranges.as_deref()) {
        if txt.chars().filter(|c| c.is_alphanumeric()).count() >= min_expected_alnum {
            return Ok((txt, target_pages, resolved_title));
        }
        best_text = txt;
    }

    #[cfg(target_os = "macos")]
    if let Some(txt) = try_pdfkit_extract(path, ranges.as_deref()) {
        if txt.chars().filter(|c| c.is_alphanumeric()).count() >= min_expected_alnum {
            return Ok((txt, target_pages, resolved_title));
        }
        if txt.len() > best_text.len() {
            best_text = txt;
        }
    }

    if let Some(txt) = try_lopdf_extract(path, target_pages.as_deref()) {
        if txt.chars().filter(|c| c.is_alphanumeric()).count()
            > best_text.chars().filter(|c| c.is_alphanumeric()).count()
        {
            best_text = txt;
        }
    }

    Ok((best_text, target_pages, resolved_title))
}

fn try_pdf_extract(path: &Path) -> Option<String> {
    let p = path.to_path_buf();
    match std::panic::catch_unwind(|| pdf_extract::extract_text(&p)) {
        Ok(Ok(txt)) => Some(txt),
        Ok(Err(e)) => {
            warn!(path = %path.display(), error = %e, "pdf_extract failed; trying resilient PDF fallbacks");
            None
        }
        Err(_) => {
            warn!(path = %path.display(), "pdf_extract panicked; trying resilient PDF fallbacks");
            None
        }
    }
}

fn try_lopdf_extract(path: &Path, target_pages: Option<&[u32]>) -> Option<String> {
    let p = path.to_path_buf();
    let pages_owned = target_pages.map(|s| s.to_vec());
    let res = std::panic::catch_unwind(move || -> Option<String> {
        let doc = lopdf::Document::load(&p).ok()?;
        let page_nums: Vec<u32> = match pages_owned {
            Some(list) => list,
            None => doc.get_pages().keys().copied().collect(),
        };
        let mut out = String::new();
        for pg in page_nums {
            match doc.extract_text(&[pg]) {
                Ok(chunk) if !chunk.trim().is_empty() => {
                    out.push_str(&chunk);
                    out.push_str("\n\n");
                }
                _ => {}
            }
        }
        Some(out)
    });
    match res {
        Ok(v) => v,
        Err(_) => {
            warn!(path = %path.display(), "lopdf text extraction panicked");
            None
        }
    }
}

fn try_pdftotext(path: &Path, ranges: Option<&[(u32, u32)]>) -> Option<String> {
    let ranges: Vec<(Option<u32>, Option<u32>)> = match ranges {
        Some(r) if !r.is_empty() => r.iter().map(|&(s, e)| (Some(s), Some(e))).collect(),
        _ => vec![(None, None)],
    };

    let mut combined = String::new();
    for (start, end) in ranges {
        let mut cmd = Command::new("pdftotext");
        cmd.arg("-layout");
        if let (Some(s), Some(e)) = (start, end) {
            cmd.args(["-f", &s.to_string(), "-l", &e.to_string()]);
        }
        cmd.arg("--").arg(path).arg("-");

        let out = match cmd.output() {
            Ok(o) => o,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => return None,
        };
        if !out.status.success() {
            return None;
        }
        combined.push_str(&String::from_utf8_lossy(&out.stdout));
        combined.push_str("\n\n");
    }
    Some(combined)
}

fn inspect_pdf(path: &Path) -> Result<(u32, Vec<TocEntry>)> {
    let p = path.to_path_buf();
    let lopdf_res = std::panic::catch_unwind(move || -> Option<(u32, Vec<TocEntry>)> {
        let doc = lopdf::Document::load(&p).ok()?;
        let total = doc.get_pages().len() as u32;
        if total == 0 {
            return None;
        }
        let toc = doc
            .get_toc()
            .ok()
            .map(|t| {
                t.toc
                    .into_iter()
                    .filter_map(|e| {
                        let pg = u32::try_from(e.page).ok()?;
                        (pg >= 1 && pg <= total).then_some(TocEntry {
                            level: e.level,
                            title: e.title.trim().to_string(),
                            page: pg,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Some((total, toc))
    });

    if let Ok(Some((total, toc))) = lopdf_res {
        if !toc.is_empty() {
            return Ok((total, toc));
        }
        #[cfg(target_os = "macos")]
        if let Some(kit) = try_pdfkit_inspect(path) {
            return Ok(kit);
        }
        return Ok((total, toc));
    }

    #[cfg(target_os = "macos")]
    if let Some(kit) = try_pdfkit_inspect(path) {
        return Ok(kit);
    }

    Err(QgenError::Ingestion(format!(
        "Could not inspect PDF structure/pages for '{}'",
        path.display()
    )))
}

#[cfg(target_os = "macos")]
const PDFKIT_SCRIPT: &str = r#"import Foundation
import PDFKit
let args = CommandLine.arguments
guard args.count >= 3 else { exit(2) }
let mode = args[1]
let url = URL(fileURLWithPath: args[2])
guard let pdf = PDFDocument(url: url) else {
    fputs("PDFKit could not open PDF\n", stderr)
    exit(3)
}
func walk(_ item: PDFOutline, _ lvl: Int, _ pdf: PDFDocument) {
    if let raw = item.label {
        let clean = raw.replacingOccurrences(of: "\t", with: " ")
            .replacingOccurrences(of: "\r", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .trimmingCharacters(in: .whitespaces)
        if !clean.isEmpty, let page = item.destination?.page {
            let p = pdf.index(for: page) + 1
            if p >= 1 { print("TOC\t\(lvl)\t\(p)\t\(clean)") }
        }
    }
    for i in 0..<item.numberOfChildren {
        if let child = item.child(at: i) { walk(child, lvl + 1, pdf) }
    }
}
if mode == "inspect" {
    print("TOTAL_PAGES:\(pdf.pageCount)")
    if let root = pdf.outlineRoot {
        for i in 0..<root.numberOfChildren {
            if let child = root.child(at: i) { walk(child, 1, pdf) }
        }
    }
} else if mode == "extract" {
    let spec = args.count >= 4 ? args[3] : "all"
    var pages: [Int] = []
    if spec == "all" {
        if pdf.pageCount > 0 { pages = Array(1...pdf.pageCount) }
    } else {
        for part in spec.split(separator: ",") {
            let b = part.split(separator: "-")
            if b.count == 2, let s = Int(b[0]), let e = Int(b[1]), s <= e {
                pages.append(contentsOf: s...e)
            } else if b.count == 1, let p = Int(b[0]) {
                pages.append(p)
            }
        }
    }
    for p in pages {
        if p >= 1 && p <= pdf.pageCount, let txt = pdf.page(at: p - 1)?.string {
            print(txt)
            print("")
        }
    }
}"#;

#[cfg(target_os = "macos")]
fn try_pdfkit_inspect(path: &Path) -> Option<(u32, Vec<TocEntry>)> {
    let out = Command::new("/usr/bin/swift")
        .arg("-e")
        .arg(PDFKIT_SCRIPT)
        .arg("inspect")
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut total = 0_u32;
    let mut toc = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("TOTAL_PAGES:") {
            total = rest.trim().parse::<u32>().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("TOC\t") {
            let parts: Vec<&str> = rest.splitn(3, '\t').collect();
            if parts.len() == 3 {
                if let (Ok(level), Ok(page)) = (parts[0].parse::<usize>(), parts[1].parse::<u32>())
                {
                    if page >= 1 {
                        toc.push(TocEntry {
                            level,
                            title: parts[2].trim().to_string(),
                            page,
                        });
                    }
                }
            }
        }
    }
    (total > 0).then_some((total, toc))
}

#[cfg(target_os = "macos")]
fn try_pdfkit_extract(path: &Path, ranges: Option<&[(u32, u32)]>) -> Option<String> {
    let spec = match ranges {
        Some(r) if !r.is_empty() => r
            .iter()
            .map(|(s, e)| format!("{s}-{e}"))
            .collect::<Vec<_>>()
            .join(","),
        _ => "all".to_string(),
    };
    let out = Command::new("/usr/bin/swift")
        .arg("-e")
        .arg(PDFKIT_SCRIPT)
        .arg("extract")
        .arg(path)
        .arg(&spec)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn parse_page_spec(spec: &str, total_pages: u32) -> Result<Vec<u32>> {
    if total_pages == 0 {
        return Err(QgenError::Ingestion("PDF has 0 pages".to_string()));
    }
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(QgenError::Config(
            "Page specification must not be empty".to_string(),
        ));
    }

    let mut selected = BTreeSet::new();
    for part in trimmed.split(',') {
        let tok = part.trim();
        if tok.is_empty() {
            return Err(QgenError::Config(format!(
                "Invalid empty segment in page specification '{spec}'"
            )));
        }
        if let Some((a, b)) = tok.split_once('-') {
            let start: u32 = a
                .trim()
                .parse()
                .map_err(|_| QgenError::Config(format!("Invalid start page '{a}' in '{spec}'")))?;
            let end: u32 = b
                .trim()
                .parse()
                .map_err(|_| QgenError::Config(format!("Invalid end page '{b}' in '{spec}'")))?;
            if start == 0 || start > end || end > total_pages {
                return Err(QgenError::Config(format!(
                    "Page range {start}-{end} out of bounds (PDF has 1..={total_pages})"
                )));
            }
            for p in start..=end {
                selected.insert(p);
            }
        } else {
            let page: u32 = tok
                .parse()
                .map_err(|_| QgenError::Config(format!("Invalid page '{tok}' in '{spec}'")))?;
            if page == 0 || page > total_pages {
                return Err(QgenError::Config(format!(
                    "Page {page} out of bounds (PDF has 1..={total_pages})"
                )));
            }
            selected.insert(page);
        }
    }

    if selected.is_empty() {
        return Err(QgenError::Config(
            "Page specification selected 0 pages".to_string(),
        ));
    }
    Ok(selected.into_iter().collect())
}

pub fn contiguous_ranges(sorted_pages: &[u32]) -> Vec<(u32, u32)> {
    let mut ranges = Vec::new();
    for &p in sorted_pages {
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == p => *end = p,
            _ => ranges.push((p, p)),
        }
    }
    ranges
}

pub fn resolve_chapter_pages(
    query: &str,
    toc: &[TocEntry],
    total_pages: u32,
) -> Result<(String, Vec<u32>)> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Err(QgenError::Config(
            "Chapter filter must not be empty".to_string(),
        ));
    }
    if toc.is_empty() {
        return Err(QgenError::Ingestion(
            "PDF has no outline/table-of-contents entries; pass --pages <start>-<end> explicitly"
                .to_string(),
        ));
    }

    let q_num = q.strip_prefix("chapter").map(str::trim).unwrap_or(&q);
    let q_is_digits = !q_num.is_empty() && q_num.chars().all(|c| c.is_ascii_digit());

    let matched_idx = toc
        .iter()
        .position(|e| e.title.trim().to_ascii_lowercase() == q)
        .or_else(|| {
            toc.iter()
                .position(|e| title_starts_with_token(&e.title.to_ascii_lowercase(), q_num))
        })
        .or_else(|| {
            toc.iter().position(|e| {
                let t = e.title.to_ascii_lowercase();
                if q_is_digits {
                    contains_bounded_token(&t, q_num)
                } else {
                    t.contains(&q)
                }
            })
        });

    let Some(idx) = matched_idx else {
        let preview: Vec<String> = toc
            .iter()
            .filter(|e| e.level <= 2)
            .take(25)
            .map(|e| format!("  - p.{}: {}", e.page, e.title))
            .collect();
        return Err(QgenError::NotFound(format!(
            "No PDF outline chapter matching '{query}'. Available chapters:\n{}",
            preview.join("\n")
        )));
    };

    let entry = &toc[idx];
    let start = entry.page.clamp(1, total_pages.max(1));
    let end = toc[idx + 1..]
        .iter()
        .find(|next| next.level <= entry.level && next.page > start)
        .map(|next| next.page.saturating_sub(1).max(start).min(total_pages))
        .unwrap_or(total_pages);

    Ok((entry.title.clone(), (start..=end).collect()))
}

fn title_starts_with_token(title_lower: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let stripped = title_lower
        .trim()
        .strip_prefix("chapter")
        .map(str::trim)
        .unwrap_or(title_lower.trim());
    if let Some(rest) = stripped.strip_prefix(token) {
        rest.is_empty()
            || rest.starts_with('.')
            || rest.starts_with(':')
            || rest.starts_with('-')
            || rest.starts_with(char::is_whitespace)
    } else {
        false
    }
}

fn contains_bounded_token(haystack: &str, digits: &str) -> bool {
    for (idx, _) in haystack.match_indices(digits) {
        let prev_digit = haystack[..idx]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        let next_digit = haystack[idx + digits.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        if !prev_digit && !next_digit {
            return true;
        }
    }
    false
}

impl PdfExtractor<'_> {
    async fn ocr_fallback(&self, pdf_path: &Path, pages: Option<&[u32]>) -> Result<String> {
        let provider = self.ocr_provider.ok_or_else(|| {
            QgenError::Ingestion(
                "PDF appears scanned (near-zero embedded text) and no Vision LLM provider is configured".to_string(),
            )
        })?;

        let tmp_dir = TempDirGuard::new()?;
        let out_prefix = tmp_dir.path.join("page");
        let pdf_owned = std::fs::canonicalize(pdf_path)?;
        let prefix_owned = out_prefix.clone();
        let (first_p, last_p) = match pages {
            Some(list) if !list.is_empty() => {
                let first = list[0];
                let last = *list.last().unwrap_or(&first);
                (first, last.min(first + 49))
            }
            _ => (1, 50),
        };

        let status = tokio::task::spawn_blocking(move || {
            Command::new("pdftoppm")
                .arg("-png")
                .arg("-r")
                .arg("150")
                .args(["-f", &first_p.to_string(), "-l", &last_p.to_string()])
                .arg("--")
                .arg(&pdf_owned)
                .arg(&prefix_owned)
                .output()
        })
        .await
        .map_err(|e| QgenError::Ingestion(format!("pdftoppm join error: {e}")))?
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                QgenError::Ingestion(
                    "Scanned PDF requires 'pdftoppm' (poppler) on PATH for Vision OCR fallback, but pdftoppm was not found".to_string(),
                )
            } else {
                QgenError::Io(e)
            }
        })?;

        if !status.status.success() {
            let stderr = truncate_chars(&String::from_utf8_lossy(&status.stderr), 512);
            return Err(QgenError::Ingestion(format!(
                "pdftoppm failed with exit code {:?}: {stderr}",
                status.status.code()
            )));
        }

        let mut page_paths: Vec<PathBuf> = std::fs::read_dir(&tmp_dir.path)?
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("png"))
            .collect();
        page_paths.sort();

        if page_paths.is_empty() {
            return Err(QgenError::Ingestion(
                "pdftoppm produced zero PNG pages for Vision OCR".to_string(),
            ));
        }

        info!(
            pages = page_paths.len(),
            "Running Vision OCR on rendered PDF pages"
        );
        let mut combined_md = String::new();
        for chunk in page_paths.chunks(4) {
            let mut png_bytes = Vec::with_capacity(chunk.len());
            for p in chunk {
                png_bytes.push(tokio::fs::read(p).await?);
            }
            let page_md = provider.ocr_images(&png_bytes).await?;
            combined_md.push_str(&page_md);
            combined_md.push_str("\n\n");
        }

        Ok(combined_md)
    }
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new() -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("qgen_ocr_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        set_private_dir_perms(&dir)?;
        Ok(Self { path: dir })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_spec_parses_ranges_and_rejects_invalid_bounds() {
        assert_eq!(parse_page_spec("3-5, 1, 4", 10).unwrap(), vec![1, 3, 4, 5]);
        assert_eq!(
            contiguous_ranges(&[1, 3, 4, 5, 8]),
            vec![(1, 1), (3, 5), (8, 8)]
        );
        assert!(parse_page_spec("0-2", 10).is_err());
        assert!(parse_page_spec("8-3", 10).is_err());
        assert!(parse_page_spec("1-15", 10).is_err());
        assert!(parse_page_spec("", 10).is_err());
    }

    #[test]
    fn chapter_resolution_handles_numeric_prefix_and_avoids_digit_collision() {
        let toc = vec![
            TocEntry {
                level: 1,
                title: "1. The Science of Genetics".into(),
                page: 14,
            },
            TocEntry {
                level: 1,
                title: "11. Transcription and RNA Processing".into(),
                page: 274,
            },
            TocEntry {
                level: 2,
                title: "11.1 Transfer of Genetic Information".into(),
                page: 275,
            },
            TocEntry {
                level: 1,
                title: "12. Translation and the Genetic Code".into(),
                page: 302,
            },
        ];

        let (t11, p11) = resolve_chapter_pages("11", &toc, 781).unwrap();
        assert_eq!(t11, "11. Transcription and RNA Processing");
        assert_eq!(*p11.first().unwrap(), 274);
        assert_eq!(*p11.last().unwrap(), 301);

        let (t1, p1) = resolve_chapter_pages("1", &toc, 781).unwrap();
        assert_eq!(t1, "1. The Science of Genetics");
        assert_eq!((*p1.first().unwrap(), *p1.last().unwrap()), (14, 273));

        let (t_last, p_last) = resolve_chapter_pages("Chapter 12", &toc, 781).unwrap();
        assert_eq!(t_last, "12. Translation and the Genetic Code");
        assert_eq!(
            (*p_last.first().unwrap(), *p_last.last().unwrap()),
            (302, 781)
        );

        assert!(resolve_chapter_pages("99", &toc, 781).is_err());
    }
}
