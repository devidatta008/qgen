use std::path::Path;

use async_trait::async_trait;
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use regex::Regex;

use crate::error::Result;
use crate::ingestion::{sha256_hex, DocumentExtractor};
use crate::schemas::document::{ChapterDoc, ExtractedTable, FormulaBlock, Section};
use crate::security::{read_bounded_bytes, strip_dangerous_control_chars, MAX_CHAPTER_BYTES};

pub struct MarkdownExtractor;
pub struct TextExtractor;

#[async_trait]
impl DocumentExtractor for MarkdownExtractor {
    async fn extract(&self, path: &Path, chapter_id: &str) -> Result<ChapterDoc> {
        let bytes = read_bounded_bytes(path, MAX_CHAPTER_BYTES)?;
        let source_hash = sha256_hex(&bytes);
        let text = strip_dangerous_control_chars(&String::from_utf8_lossy(&bytes));
        Ok(parse_markdown_str(
            &text,
            chapter_id,
            &path.display().to_string(),
            &source_hash,
        ))
    }
}

#[async_trait]
impl DocumentExtractor for TextExtractor {
    async fn extract(&self, path: &Path, chapter_id: &str) -> Result<ChapterDoc> {
        let bytes = read_bounded_bytes(path, MAX_CHAPTER_BYTES)?;
        let source_hash = sha256_hex(&bytes);
        let raw = strip_dangerous_control_chars(&String::from_utf8_lossy(&bytes));
        let normalized = normalize_plain_text_to_markdown(&raw);
        Ok(parse_markdown_str(
            &normalized,
            chapter_id,
            &path.display().to_string(),
            &source_hash,
        ))
    }
}

/// Convert plain text numbered headings (`1. Title`, `1.2 Subtitle`, `Chapter 3: ...`) into Markdown headings.
pub fn normalize_plain_text_to_markdown(raw: &str) -> String {
    let numbered_re = Regex::new(r"^\s*(\d+(?:\.\d+)*\.?)\s+([A-Z][^\n]{2,80})\s*$").ok();
    let chapter_re = Regex::new(r"(?i)^\s*(chapter|section|unit)\s+\d+[:.\-\s]+(.+)$").ok();
    let cleaned = raw.replace('\u{0C}', "\n\n");
    let mut out = String::with_capacity(cleaned.len());

    for line in cleaned.lines() {
        let trimmed = line.trim();
        if !trimmed.ends_with('?') {
            if let Some(re) = &chapter_re {
                if let Some(caps) = re.captures(trimmed) {
                    let title = caps.get(0).map(|m| m.as_str().trim()).unwrap_or(trimmed);
                    out.push_str("# ");
                    out.push_str(title);
                    out.push('\n');
                    continue;
                }
            }
            if let Some(re) = &numbered_re {
                if let Some(caps) = re.captures(trimmed) {
                    let num = caps
                        .get(1)
                        .map(|m| m.as_str())
                        .unwrap_or("")
                        .trim_end_matches('.');
                    let depth = num.split('.').count().clamp(1, 4);
                    for _ in 0..depth {
                        out.push('#');
                    }
                    out.push(' ');
                    out.push_str(trimmed);
                    out.push('\n');
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Parse Markdown with `pulldown-cmark` AST, preserving heading hierarchy, tables, and LaTeX formulas.
pub fn parse_markdown_str(
    input: &str,
    chapter_id: &str,
    source_path: &str,
    source_hash: &str,
) -> ChapterDoc {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_MATH;
    let parser = Parser::new_ext(input, opts);

    let mut chapter_title: Option<String> = None;
    let mut heading_stack: Vec<(u8, String)> = Vec::new();
    let mut sections: Vec<Section> = Vec::new();
    let mut tables: Vec<ExtractedTable> = Vec::new();
    let mut formulas: Vec<FormulaBlock> = Vec::new();

    let mut current_section = Section {
        id: "S01".to_string(),
        heading: "Overview".to_string(),
        level: 1,
        parent_headings: Vec::new(),
        body: String::new(),
        table_ids: Vec::new(),
        formula_ids: Vec::new(),
    };
    let mut has_explicit_section = false;

    let mut in_heading: Option<u8> = None;
    let mut heading_buf = String::new();

    let mut in_table = false;
    let mut in_table_head = false;
    let mut in_cell = false;
    let mut table_headers: Vec<String> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut cell_buf = String::new();
    let mut last_paragraph = String::new();
    let mut in_paragraph = false;
    let mut para_buf = String::new();
    let mut in_code_block = false;

    for event in parser {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                in_heading = Some(heading_level_num(level));
                heading_buf.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                let lvl = in_heading.take().unwrap_or(1);
                let title = heading_buf.trim().to_string();
                if lvl == 1 && chapter_title.is_none() && !title.is_empty() {
                    chapter_title = Some(title.clone());
                }

                while let Some((top_lvl, _)) = heading_stack.last() {
                    if *top_lvl >= lvl {
                        heading_stack.pop();
                    } else {
                        break;
                    }
                }
                let parents: Vec<String> = heading_stack.iter().map(|(_, h)| h.clone()).collect();
                heading_stack.push((lvl, title.clone()));

                if has_explicit_section || !current_section.body.trim().is_empty() {
                    current_section.body = current_section.body.trim().to_string();
                    sections.push(current_section);
                }
                has_explicit_section = true;
                let next_id = format!("S{:02}", sections.len() + 1);
                current_section = Section {
                    id: next_id,
                    heading: title,
                    level: lvl,
                    parent_headings: parents,
                    body: String::new(),
                    table_ids: Vec::new(),
                    formula_ids: Vec::new(),
                };
                last_paragraph.clear();
            }
            Event::Start(Tag::Paragraph) => {
                in_paragraph = true;
                para_buf.clear();
            }
            Event::End(TagEnd::Paragraph) => {
                in_paragraph = false;
                let p = para_buf.trim().to_string();
                if !p.is_empty() {
                    if !current_section.body.is_empty() {
                        current_section.body.push_str("\n\n");
                    }
                    current_section.body.push_str(&p);
                    last_paragraph = p;
                }
            }
            Event::Start(Tag::CodeBlock(_)) => {
                in_code_block = true;
                if !current_section.body.is_empty() {
                    current_section.body.push_str("\n\n```\n");
                } else {
                    current_section.body.push_str("```\n");
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
                current_section.body.push_str("\n```");
            }
            Event::Start(Tag::List(_)) => {
                if !current_section.body.is_empty() {
                    current_section.body.push('\n');
                }
            }
            Event::Start(Tag::Item) => {
                current_section.body.push_str("\n- ");
            }
            Event::Start(Tag::Table(_)) => {
                in_table = true;
                table_headers.clear();
                table_rows.clear();
            }
            Event::End(TagEnd::Table) => {
                in_table = false;
                let tid = format!("T{:02}", tables.len() + 1);
                let caption = derive_table_caption(
                    &last_paragraph,
                    &current_section.heading,
                    tables.len() + 1,
                );
                let units_note = detect_units_note(&caption, &table_headers);
                let table = ExtractedTable {
                    id: tid.clone(),
                    caption,
                    headers: table_headers.clone(),
                    rows: table_rows.clone(),
                    units_note,
                };
                if !current_section.body.is_empty() {
                    current_section.body.push_str("\n\n");
                }
                current_section
                    .body
                    .push_str(&format_table_markdown(&table));
                current_section.table_ids.push(tid);
                tables.push(table);
            }
            Event::Start(Tag::TableHead) => {
                in_table_head = true;
                current_row.clear();
            }
            Event::End(TagEnd::TableHead) => {
                in_table_head = false;
                table_headers = std::mem::take(&mut current_row);
            }
            Event::Start(Tag::TableRow) => {
                current_row.clear();
            }
            Event::End(TagEnd::TableRow) => {
                if !in_table_head && !current_row.is_empty() {
                    table_rows.push(std::mem::take(&mut current_row));
                }
            }
            Event::Start(Tag::TableCell) => {
                in_cell = true;
                cell_buf.clear();
            }
            Event::End(TagEnd::TableCell) => {
                in_cell = false;
                current_row.push(cell_buf.trim().to_string());
            }
            Event::InlineMath(tex) => {
                let clean = tex.trim().to_string();
                let rendered = format!("${clean}$");
                append_text_target(
                    &rendered,
                    in_heading.is_some(),
                    in_cell,
                    in_paragraph,
                    &mut heading_buf,
                    &mut cell_buf,
                    &mut para_buf,
                    &mut current_section.body,
                );
                if !clean.is_empty() {
                    record_formula(&clean, false, &mut formulas, &mut current_section);
                }
            }
            Event::DisplayMath(tex) => {
                let clean = tex.trim().to_string();
                let rendered = format!("$${clean}$$");
                append_text_target(
                    &rendered,
                    in_heading.is_some(),
                    in_cell,
                    in_paragraph,
                    &mut heading_buf,
                    &mut cell_buf,
                    &mut para_buf,
                    &mut current_section.body,
                );
                if !clean.is_empty() {
                    record_formula(&clean, true, &mut formulas, &mut current_section);
                }
            }
            Event::Text(text) => {
                append_text_target(
                    &text,
                    in_heading.is_some(),
                    in_cell,
                    in_paragraph,
                    &mut heading_buf,
                    &mut cell_buf,
                    &mut para_buf,
                    &mut current_section.body,
                );
            }
            Event::Code(code) => {
                let rendered = if in_table || in_heading.is_some() {
                    code.to_string()
                } else {
                    format!("`{code}`")
                };
                append_text_target(
                    &rendered,
                    in_heading.is_some(),
                    in_cell,
                    in_paragraph,
                    &mut heading_buf,
                    &mut cell_buf,
                    &mut para_buf,
                    &mut current_section.body,
                );
            }
            Event::SoftBreak => {
                let sep = if in_code_block { "\n" } else { " " };
                append_text_target(
                    sep,
                    in_heading.is_some(),
                    in_cell,
                    in_paragraph,
                    &mut heading_buf,
                    &mut cell_buf,
                    &mut para_buf,
                    &mut current_section.body,
                );
            }
            Event::HardBreak => {
                append_text_target(
                    "\n",
                    in_heading.is_some(),
                    in_cell,
                    in_paragraph,
                    &mut heading_buf,
                    &mut cell_buf,
                    &mut para_buf,
                    &mut current_section.body,
                );
            }
            _ => {}
        }
    }

    if !current_section.body.trim().is_empty() || sections.is_empty() {
        current_section.body = current_section.body.trim().to_string();
        sections.push(current_section);
    }

    let title = chapter_title
        .or_else(|| sections.first().map(|s| s.heading.clone()))
        .unwrap_or_else(|| chapter_id.to_string());

    ChapterDoc {
        chapter_id: chapter_id.to_string(),
        title,
        source_path: source_path.to_string(),
        source_hash: source_hash.to_string(),
        sections,
        tables,
        formulas,
    }
}

#[allow(clippy::too_many_arguments)]
fn append_text_target(
    text: &str,
    in_heading: bool,
    in_cell: bool,
    in_paragraph: bool,
    heading_buf: &mut String,
    cell_buf: &mut String,
    para_buf: &mut String,
    section_body: &mut String,
) {
    if in_heading {
        heading_buf.push_str(text);
    } else if in_cell {
        cell_buf.push_str(text);
    } else if in_paragraph {
        para_buf.push_str(text);
    } else {
        section_body.push_str(text);
    }
}

fn record_formula(
    latex: &str,
    is_display: bool,
    formulas: &mut Vec<FormulaBlock>,
    section: &mut Section,
) {
    // Skip tiny trivial single-token variable mentions unless display math, keeping formula catalog dense and signal-rich.
    if !is_display
        && !latex.contains('=')
        && !latex.contains('\\')
        && !latex.contains('^')
        && !latex.contains('_')
    {
        return;
    }
    if let Some(existing) = formulas.iter().find(|f| f.latex == latex) {
        if !section.formula_ids.contains(&existing.id) {
            section.formula_ids.push(existing.id.clone());
        }
        return;
    }
    let fid = format!("F{:02}", formulas.len() + 1);
    formulas.push(FormulaBlock {
        id: fid.clone(),
        latex: latex.to_string(),
        context: section.heading.clone(),
        is_display,
    });
    section.formula_ids.push(fid);
}

fn heading_level_num(lvl: HeadingLevel) -> u8 {
    match lvl {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn derive_table_caption(last_para: &str, section_heading: &str, idx: usize) -> String {
    let trimmed = last_para.trim();
    if trimmed.to_ascii_lowercase().starts_with("table") && trimmed.len() <= 160 {
        trimmed.to_string()
    } else {
        format!("Table {idx}: {section_heading}")
    }
}

fn detect_units_note(caption: &str, headers: &[String]) -> Option<String> {
    let mut unit_hints = Vec::new();
    for h in headers {
        if let (Some(start), Some(end)) = (h.find('('), h.rfind(')')) {
            if end > start + 1 {
                unit_hints.push(h.trim().to_string());
            }
        }
    }
    if caption.to_ascii_lowercase().contains("unit") || caption.contains("SI") {
        unit_hints.push(caption.to_string());
    }
    (!unit_hints.is_empty()).then(|| unit_hints.join("; "))
}

pub fn format_table_markdown(table: &ExtractedTable) -> String {
    if table.headers.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "*{}*\n\n| {} |\n| {} |",
        table.caption,
        table.headers.join(" | "),
        vec!["---"; table.headers.len()].join(" | ")
    );
    for row in &table.rows {
        out.push_str("\n| ");
        out.push_str(&row.join(" | "));
        out.push_str(" |");
    }
    out
}
