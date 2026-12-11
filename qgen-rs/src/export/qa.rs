use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Serialize;

use crate::error::Result;
use crate::export::format_payload_block;
use crate::schemas::audit::TelemetrySummary;
use crate::schemas::question::McqItem;
use crate::storage::repo::StoredQuestion;

#[derive(Debug, Clone, Serialize)]
pub struct CompactQuestion {
    pub number: usize,
    pub question: String,
    pub options: BTreeMap<char, String>,
    pub answer: char,
    pub formatted: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QaJsonExport<'a> {
    pub chapter_id: &'a str,
    pub questions: Vec<CompactQuestion>,
    pub telemetry: &'a TelemetrySummary,
}

pub fn format_compact_question(number: usize, item: &McqItem) -> CompactQuestion {
    let payload = format_payload_block(item);
    let question = if payload.is_empty() {
        item.stem.trim().to_string()
    } else {
        format!("{}\n{}", item.stem.trim(), payload)
    };

    let mut options = BTreeMap::new();
    for opt in &item.options {
        options.insert(opt.label, opt.text.trim().to_string());
    }

    let mut formatted = format!("Q{number}. {question}\n");
    for opt in &item.options {
        let _ = writeln!(&mut formatted, "{}) {}", opt.label, opt.text.trim());
    }
    let _ = write!(&mut formatted, "Answer: {}", item.correct_label);

    CompactQuestion {
        number,
        question,
        options,
        answer: item.correct_label,
        formatted,
    }
}

pub fn render_qa_json(
    chapter_id: &str,
    accepted: &[StoredQuestion],
    telemetry: &TelemetrySummary,
) -> Result<String> {
    let questions = accepted
        .iter()
        .enumerate()
        .map(|(i, q)| format_compact_question(i + 1, &q.item))
        .collect();
    let payload = QaJsonExport {
        chapter_id,
        questions,
        telemetry,
    };
    Ok(serde_json::to_string_pretty(&payload)?)
}

pub fn render_qa_text(accepted: &[StoredQuestion]) -> String {
    accepted
        .iter()
        .enumerate()
        .map(|(i, q)| format_compact_question(i + 1, &q.item).formatted)
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::schemas::audit::{AuditReport, AuditStatus};
    use crate::schemas::blueprint::{BloomLevel, Difficulty};
    use crate::schemas::question::{OptionItem, QuestionPayload, QuestionType};

    #[test]
    fn formats_question_in_exact_compact_qa_and_json_layout() {
        let item = McqItem {
            id: Uuid::new_v4(),
            chapter_id: "botany_01".into(),
            question_type: QuestionType::ConceptualCase,
            bloom_level: BloomLevel::Apply,
            difficulty: Difficulty::Medium,
            tested_concept_ids: vec!["C01".into()],
            stem: "Alcohol Dehydrogenase activity low in roots of?".into(),
            payload: QuestionPayload::ConceptualCase { scenario: None },
            options: [
                OptionItem {
                    label: 'A',
                    text: "Maize".into(),
                    is_correct: true,
                    distractor_misconception: None,
                },
                OptionItem {
                    label: 'B',
                    text: "Rice".into(),
                    is_correct: false,
                    distractor_misconception: Some("Flood-tolerant crop".into()),
                },
                OptionItem {
                    label: 'C',
                    text: "Sugarcane".into(),
                    is_correct: false,
                    distractor_misconception: Some("Different metabolism".into()),
                },
                OptionItem {
                    label: 'D',
                    text: "Barley".into(),
                    is_correct: false,
                    distractor_misconception: Some("Wrong monocot".into()),
                },
            ],
            correct_label: 'A',
            detailed_explanation: "Explanation".into(),
        };
        let stored = vec![StoredQuestion {
            item,
            audit: AuditReport {
                math_check: None,
                blind_solve: None,
                critic_score: None,
                refinement_attempts: 0,
                final_status: AuditStatus::Accepted,
            },
        }];

        let text = render_qa_text(&stored);
        assert_eq!(
            text,
            "Q1. Alcohol Dehydrogenase activity low in roots of?\nA) Maize\nB) Rice\nC) Sugarcane\nD) Barley\nAnswer: A"
        );

        let json_str = render_qa_json("botany_01", &stored, &TelemetrySummary::default()).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(val["questions"][0]["number"], 1);
        assert_eq!(val["questions"][0]["answer"], "A");
        assert_eq!(val["questions"][0]["options"]["A"], "Maize");
        assert_eq!(val["questions"][0]["formatted"], text);
    }
}
