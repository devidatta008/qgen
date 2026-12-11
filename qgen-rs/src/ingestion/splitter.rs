use std::collections::HashMap;

use serde::Serialize;

use crate::schemas::document::{ChapterDoc, ExtractedTable, FormulaBlock, Section};

#[derive(Debug, Clone, Serialize)]
pub struct SectionWindow {
    pub window_index: usize,
    pub section_ids: Vec<String>,
    pub text: String,
    pub tables: Vec<ExtractedTable>,
    pub formulas: Vec<FormulaBlock>,
    pub approx_tokens: usize,
}

pub fn approx_tokens(text: &str) -> usize {
    (text.len() / 4).max(1)
}

/// Group `ChapterDoc` sections into token-budgeted windows while keeping parent headings, tables, and formulas intact.
pub fn split_chapter_into_windows(doc: &ChapterDoc, max_tokens: usize) -> Vec<SectionWindow> {
    let budget = max_tokens.max(400);
    let table_map: HashMap<&str, &ExtractedTable> =
        doc.tables.iter().map(|t| (t.id.as_str(), t)).collect();
    let formula_map: HashMap<&str, &FormulaBlock> =
        doc.formulas.iter().map(|f| (f.id.as_str(), f)).collect();

    let mut windows = Vec::new();
    let mut cur_sections = Vec::new();
    let mut cur_text = String::new();
    let mut cur_tables: Vec<ExtractedTable> = Vec::new();
    let mut cur_formulas: Vec<FormulaBlock> = Vec::new();

    for sec in &doc.sections {
        let rendered = render_section(sec);
        let sec_tokens = approx_tokens(&rendered);

        if !cur_text.is_empty() && approx_tokens(&cur_text) + sec_tokens > budget {
            windows.push(SectionWindow {
                window_index: windows.len(),
                section_ids: std::mem::take(&mut cur_sections),
                approx_tokens: approx_tokens(&cur_text),
                text: std::mem::take(&mut cur_text),
                tables: std::mem::take(&mut cur_tables),
                formulas: std::mem::take(&mut cur_formulas),
            });
        }

        if sec_tokens > budget {
            // Split oversized single section along paragraph boundaries without cutting tables.
            let header_prefix = format_section_header(sec);
            for para in sec.body.split("\n\n") {
                let p_tokens = approx_tokens(para);
                if !cur_text.is_empty() && approx_tokens(&cur_text) + p_tokens > budget {
                    windows.push(SectionWindow {
                        window_index: windows.len(),
                        section_ids: cur_sections.clone(),
                        approx_tokens: approx_tokens(&cur_text),
                        text: std::mem::take(&mut cur_text),
                        tables: std::mem::take(&mut cur_tables),
                        formulas: std::mem::take(&mut cur_formulas),
                    });
                }
                if cur_text.is_empty() {
                    cur_text.push_str(&header_prefix);
                }
                cur_text.push_str("\n\n");
                cur_text.push_str(para);
                if !cur_sections.contains(&sec.id) {
                    cur_sections.push(sec.id.clone());
                }
            }
        } else {
            if !cur_text.is_empty() {
                cur_text.push_str("\n\n");
            }
            cur_text.push_str(&rendered);
            cur_sections.push(sec.id.clone());
        }

        for tid in &sec.table_ids {
            if let Some(t) = table_map.get(tid.as_str()) {
                if !cur_tables.iter().any(|x| x.id == t.id) {
                    cur_tables.push((*t).clone());
                }
            }
        }
        for fid in &sec.formula_ids {
            if let Some(f) = formula_map.get(fid.as_str()) {
                if !cur_formulas.iter().any(|x| x.id == f.id) {
                    cur_formulas.push((*f).clone());
                }
            }
        }
    }

    if !cur_text.is_empty() {
        windows.push(SectionWindow {
            window_index: windows.len(),
            section_ids: cur_sections,
            approx_tokens: approx_tokens(&cur_text),
            text: cur_text,
            tables: cur_tables,
            formulas: cur_formulas,
        });
    }

    windows
}

fn format_section_header(sec: &Section) -> String {
    let breadcrumb = if sec.parent_headings.is_empty() {
        sec.heading.clone()
    } else {
        format!("{} > {}", sec.parent_headings.join(" > "), sec.heading)
    };
    format!("[{}] {}", sec.id, breadcrumb)
}

fn render_section(sec: &Section) -> String {
    format!("{}\n\n{}", format_section_header(sec), sec.body)
}
