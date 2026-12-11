use serde::Serialize;

use crate::error::Result;
use crate::schemas::audit::{AuditReport, TelemetrySummary};
use crate::schemas::question::McqItem;
use crate::storage::repo::StoredQuestion;

#[derive(Serialize)]
struct JsonQuestionEntry<'a> {
    item: &'a McqItem,
    audit: &'a AuditReport,
}

#[derive(Serialize)]
struct JsonBankExport<'a> {
    chapter_id: &'a str,
    telemetry: &'a TelemetrySummary,
    accepted_questions: Vec<JsonQuestionEntry<'a>>,
}

pub fn render_json(
    chapter_id: &str,
    accepted: &[StoredQuestion],
    telemetry: &TelemetrySummary,
) -> Result<String> {
    let payload = JsonBankExport {
        chapter_id,
        telemetry,
        accepted_questions: accepted
            .iter()
            .map(|q| JsonQuestionEntry {
                item: &q.item,
                audit: &q.audit,
            })
            .collect(),
    };
    Ok(serde_json::to_string_pretty(&payload)?)
}
