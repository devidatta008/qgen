pub mod agririse;
pub mod csv;
pub mod json;
pub mod markdown;
pub mod qa;

use std::fmt::Write as _;
use std::path::Path;

use clap::ValueEnum;

use crate::error::{QgenError, Result};
use crate::export::agririse::AgririseExportOptions;
use crate::schemas::audit::TelemetrySummary;
use crate::schemas::question::{McqItem, QuestionPayload};
use crate::security::{
    refuse_symlink_target, set_private_file_perms, validate_chapter_id, validate_output_path,
};
use crate::storage::Db;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportFormat {
    Json,
    QaJson,
    Qa,
    Markdown,
    Csv,
    Agririse,
}

pub async fn export_chapter(
    db: &Db,
    chapter_id: &str,
    format: ExportFormat,
    out_path: &Path,
) -> Result<TelemetrySummary> {
    export_chapter_with_options(
        db,
        chapter_id,
        format,
        out_path,
        &AgririseExportOptions::default(),
    )
    .await
}

pub async fn export_chapter_with_options(
    db: &Db,
    chapter_id: &str,
    format: ExportFormat,
    out_path: &Path,
    agririse_opts: &AgririseExportOptions<'_>,
) -> Result<TelemetrySummary> {
    validate_chapter_id(chapter_id)?;
    validate_output_path(out_path)?;
    refuse_symlink_target(out_path)?;

    let accepted = db.list_questions(chapter_id, true).await?;
    let telemetry = db.get_chapter_telemetry(chapter_id).await?;
    if accepted.is_empty() && telemetry.total_attempted == 0 {
        return Err(QgenError::NotFound(format!(
            "No generated questions or telemetry found for chapter_id '{chapter_id}'"
        )));
    }

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }

    let content = match format {
        ExportFormat::Json => json::render_json(chapter_id, &accepted, &telemetry)?,
        ExportFormat::QaJson => qa::render_qa_json(chapter_id, &accepted, &telemetry)?,
        ExportFormat::Qa => qa::render_qa_text(&accepted),
        ExportFormat::Markdown => markdown::render_markdown(chapter_id, &accepted, &telemetry),
        ExportFormat::Csv => csv::render_csv(&accepted),
        ExportFormat::Agririse => {
            let pack = db.get_concept_pack(chapter_id).await?;
            agririse::render_agririse_json(chapter_id, &accepted, pack.as_ref(), agririse_opts)?
        }
    };

    tokio::fs::write(out_path, content).await?;
    set_private_file_perms(out_path)?;
    Ok(telemetry)
}

pub(crate) fn format_payload_block(item: &McqItem) -> String {
    let mut out = String::new();
    match &item.payload {
        QuestionPayload::Numerical {
            given_data,
            expected_unit,
            ..
        } => {
            if !given_data.is_empty() {
                let _ = writeln!(&mut out, "Given: {}", given_data.join("; "));
            }
            let _ = writeln!(&mut out, "Expected Unit: {expected_unit}");
        }
        QuestionPayload::DataBased { table_markdown, .. } => {
            let _ = writeln!(&mut out, "{table_markdown}");
        }
        QuestionPayload::AssertionReason { assertion, reason } => {
            let _ = writeln!(&mut out, "Assertion (A): {assertion}");
            let _ = writeln!(&mut out, "Reason (R): {reason}");
        }
        QuestionPayload::StatementBased { statements } => {
            for s in statements {
                let _ = writeln!(&mut out, "{s}");
            }
        }
        QuestionPayload::MatchFollowing { list_a, list_b } => {
            let _ = writeln!(&mut out, "List A: {}", list_a.join(" | "));
            let _ = writeln!(&mut out, "List B: {}", list_b.join(" | "));
        }
        QuestionPayload::ConceptualCase { scenario } => {
            if let Some(sc) = scenario {
                let _ = writeln!(&mut out, "Scenario: {sc}");
            }
        }
    }
    out.trim_end().to_string()
}
