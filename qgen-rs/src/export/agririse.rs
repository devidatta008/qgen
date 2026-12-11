use std::collections::HashMap;
use std::fmt::Write as _;

use serde::Serialize;

use crate::error::{QgenError, Result};
use crate::schemas::blueprint::Difficulty;
use crate::schemas::knowledge::ConceptPack;
use crate::schemas::question::{McqItem, QuestionPayload};
use crate::security::strip_dangerous_control_chars;
use crate::storage::repo::StoredQuestion;

/// Supabase `public.quiz_questions.question` enforces `char_length(question) <= 4000`.
const MAX_AGRIRISE_QUESTION_CHARS: usize = 4000;

#[derive(Debug, Clone, Default)]
pub struct AgririseExportOptions<'a> {
    pub course_code: Option<&'a str>,
    pub topic: Option<&'a str>,
    pub exam_type: Option<&'a str>,
    pub difficulty: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgririseQuestion {
    pub id: String,
    pub course_code: String,
    pub topic: String,
    pub question: String,
    pub options: [String; 4],
    pub correct_index: usize,
    pub explanation: String,
    pub citation: Option<String>,
    pub year: Option<i32>,
    pub exam_type: String,
    pub difficulty: String,
    pub is_active: bool,
}

pub fn render_agririse_json(
    chapter_id: &str,
    accepted: &[StoredQuestion],
    pack: Option<&ConceptPack>,
    opts: &AgririseExportOptions<'_>,
) -> Result<String> {
    let course_code = opts
        .course_code
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "GENERAL".to_string());

    let default_topic = opts
        .topic
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| derive_topic(chapter_id, pack));

    let exam_type = opts
        .exam_type
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Practice")
        .to_string();

    let difficulty_override = opts
        .difficulty
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_difficulty_label);

    let concept_titles: HashMap<&str, &str> = pack
        .map(|p| {
            p.concepts
                .iter()
                .map(|c| (c.id.as_str(), c.title.as_str()))
                .collect()
        })
        .unwrap_or_default();

    let chapter_label = pack
        .map(|p| p.chapter_title.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(chapter_id);

    let mut rows = Vec::with_capacity(accepted.len());
    for (idx, entry) in accepted.iter().enumerate() {
        let item = &entry.item;
        let question = strip_dangerous_control_chars(&format_agririse_question_text(item));
        let char_len = question.chars().count();
        if char_len > MAX_AGRIRISE_QUESTION_CHARS {
            return Err(QgenError::SchemaValidation(format!(
                "Question #{} ({}) is {char_len} chars, exceeding AgriRise limit ({MAX_AGRIRISE_QUESTION_CHARS})",
                idx + 1,
                item.id
            )));
        }

        let correct_index = resolve_correct_index(item)?;
        let options: [String; 4] = [
            strip_dangerous_control_chars(item.options[0].text.trim()),
            strip_dangerous_control_chars(item.options[1].text.trim()),
            strip_dangerous_control_chars(item.options[2].text.trim()),
            strip_dangerous_control_chars(item.options[3].text.trim()),
        ];

        let difficulty = difficulty_override
            .clone()
            .unwrap_or_else(|| map_difficulty_for_app(item.difficulty).to_string());

        let citation = build_citation(chapter_label, item, &concept_titles);

        rows.push(AgririseQuestion {
            // Prefix `qgen_` intentionally avoids `q_gen_`, which AgriRise purges as legacy starter data.
            id: format!("qgen_{}", item.id),
            course_code: course_code.clone(),
            topic: default_topic.clone(),
            question,
            options,
            correct_index,
            explanation: strip_dangerous_control_chars(item.detailed_explanation.trim()),
            citation: Some(citation),
            year: None,
            exam_type: exam_type.clone(),
            difficulty,
            is_active: true,
        });
    }

    // One compact JSON object per line keeps valid JSON while avoiding mobile TextField layout lag.
    let mut out = String::from("[\n");
    for (idx, row) in rows.iter().enumerate() {
        if idx > 0 {
            out.push_str(",\n");
        }
        out.push_str("  ");
        out.push_str(&serde_json::to_string(row)?);
    }
    out.push_str("\n]\n");
    Ok(out)
}

fn derive_topic(chapter_id: &str, pack: Option<&ConceptPack>) -> String {
    if let Some(p) = pack {
        let trimmed = p.chapter_title.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    chapter_id.to_string()
}

fn map_difficulty_for_app(difficulty: Difficulty) -> &'static str {
    match difficulty {
        Difficulty::Medium => "Medium",
        // AgriRise v1.27.1 QuizQuestionEditorSheet dropdown only includes Easy/Medium/Hard.
        Difficulty::Hard | Difficulty::Olympiad => "Hard",
    }
}

fn normalize_difficulty_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "easy" => "Easy".to_string(),
        "medium" => "Medium".to_string(),
        "hard" | "olympiad" => "Hard".to_string(),
        _ => raw.trim().to_string(),
    }
}

fn resolve_correct_index(item: &McqItem) -> Result<usize> {
    if let Some(pos) = item
        .options
        .iter()
        .position(|o| o.label == item.correct_label)
    {
        if pos < 4 {
            return Ok(pos);
        }
    }
    match item.correct_label {
        'A' => Ok(0),
        'B' => Ok(1),
        'C' => Ok(2),
        'D' => Ok(3),
        other => Err(QgenError::SchemaValidation(format!(
            "Invalid correct_label '{other}' on question {}",
            item.id
        ))),
    }
}

fn build_citation(
    chapter_label: &str,
    item: &McqItem,
    concept_titles: &HashMap<&str, &str>,
) -> String {
    let concept_part = item
        .tested_concept_ids
        .first()
        .map(|cid| match concept_titles.get(cid.as_str()) {
            Some(title) => format!("{cid}: {title}"),
            None => cid.clone(),
        })
        .unwrap_or_default();

    if concept_part.is_empty() {
        format!(
            "{chapter_label} [{:?} · {:?}]",
            item.bloom_level, item.difficulty
        )
    } else {
        format!(
            "{chapter_label} · {concept_part} [{:?} · {:?}]",
            item.bloom_level, item.difficulty
        )
    }
}

pub fn format_agririse_question_text(item: &McqItem) -> String {
    let stem = item.stem.trim();
    match &item.payload {
        QuestionPayload::Numerical {
            given_data,
            expected_unit,
            ..
        } => {
            let mut out = stem.to_string();
            let non_empty: Vec<&str> = given_data
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if !non_empty.is_empty() {
                out.push_str("\n\nGiven:");
                for entry in non_empty {
                    let _ = write!(&mut out, "\n• {entry}");
                }
            }
            let unit = expected_unit.trim();
            if !unit.is_empty() {
                let _ = write!(&mut out, "\nExpected Unit: {unit}");
            }
            out
        }
        QuestionPayload::DataBased { table_markdown, .. } => {
            let formatted_table = format_markdown_table_for_mobile(table_markdown);
            if formatted_table.is_empty() {
                stem.to_string()
            } else {
                format!("{stem}\n\n{formatted_table}")
            }
        }
        QuestionPayload::AssertionReason { assertion, reason } => {
            format!(
                "{stem}\n\nAssertion (A): {}\n\nReason (R): {}",
                assertion.trim(),
                reason.trim()
            )
        }
        QuestionPayload::StatementBased { statements } => {
            let joined = statements
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if joined.is_empty() {
                stem.to_string()
            } else {
                format!("{stem}\n\n{joined}")
            }
        }
        QuestionPayload::MatchFollowing { list_a, list_b } => {
            let a_lines = list_a
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let b_lines = list_b
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            format!("{stem}\n\nList A:\n{a_lines}\n\nList B:\n{b_lines}")
        }
        QuestionPayload::ConceptualCase { scenario } => match scenario {
            Some(sc) if !sc.trim().is_empty() => format!("{stem}\n\nScenario: {}", sc.trim()),
            _ => stem.to_string(),
        },
    }
}

/// Converts a GFM pipe table into clean bulleted rows so plain mobile Text widgets
/// render tabular prompts cleanly without horizontal pipe wrapping.
fn format_markdown_table_for_mobile(md: &str) -> String {
    let trimmed = md.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() < 3 {
        return trimmed.to_string();
    }

    let mut parsed_rows = Vec::with_capacity(lines.len());
    for line in &lines {
        if !line.contains('|') {
            return trimmed.to_string();
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        parsed_rows.push(cells);
    }

    let headers = &parsed_rows[0];
    let sep = &parsed_rows[1];
    let is_valid_sep = sep.len() == headers.len()
        && sep.iter().all(|c| {
            let compact: String = c.chars().filter(|ch| !ch.is_whitespace()).collect();
            !compact.is_empty()
                && compact.contains('-')
                && compact.chars().all(|ch| ch == '-' || ch == ':')
        });
    if !is_valid_sep || headers.is_empty() {
        return trimmed.to_string();
    }

    let mut out = String::from("Data Table:");
    for (row_idx, row) in parsed_rows[2..].iter().enumerate() {
        if row.len() != headers.len() {
            return trimmed.to_string();
        }
        if headers.len() == 2 {
            let k = if row[0].is_empty() { "-" } else { row[0] };
            let v = if row[1].is_empty() { "-" } else { row[1] };
            let _ = write!(&mut out, "\n• {k}: {v}");
        } else if headers.len() > 2 {
            let first = if row[0].is_empty() { "-" } else { row[0] };
            let _ = write!(&mut out, "\n\n{}) {first}", row_idx + 1);
            for i in 1..headers.len() {
                let val = if row[i].is_empty() { "-" } else { row[i] };
                let _ = write!(&mut out, "\n   • {}: {val}", headers[i]);
            }
        } else {
            let val = if row[0].is_empty() { "-" } else { row[0] };
            let _ = write!(&mut out, "\n• {}: {val}", headers[0]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::schemas::audit::{AuditReport, AuditStatus};
    use crate::schemas::blueprint::{BloomLevel, Difficulty};
    use crate::schemas::knowledge::{ConceptNode, ConceptPack};
    use crate::schemas::question::{OptionItem, QuestionPayload, QuestionType};

    fn dummy_audit() -> AuditReport {
        AuditReport {
            math_check: None,
            blind_solve: None,
            critic_score: None,
            refinement_attempts: 0,
            final_status: AuditStatus::Accepted,
        }
    }

    fn make_options(correct_idx: usize) -> [OptionItem; 4] {
        let labels = ['A', 'B', 'C', 'D'];
        std::array::from_fn(|i| OptionItem {
            label: labels[i],
            text: format!("Option {}", labels[i]),
            is_correct: i == correct_idx,
            distractor_misconception: (i != correct_idx).then(|| format!("Misconception {i}")),
        })
    }

    #[test]
    fn renders_all_archetypes_in_agririse_schema_with_safe_ids_and_difficulty() {
        let pack = ConceptPack {
            chapter_id: "ch11_transcription".into(),
            chapter_title: "11. Transcription and RNA Processing".into(),
            source_hash: "abc".into(),
            concepts: vec![ConceptNode {
                id: "C01".into(),
                title: "Central Dogma".into(),
                section_ref: "11.1".into(),
                core_explanation: "RNA synthesis".into(),
                edge_cases_and_exceptions: vec![],
                common_misconceptions: vec![],
                prerequisite_ids: vec![],
                related_ids: vec![],
            }],
            formulas: vec![],
            causal_links: vec![],
            data_tables: vec![],
        };

        let items = vec![
            StoredQuestion {
                item: McqItem {
                    id: Uuid::new_v4(),
                    chapter_id: "ch11_transcription".into(),
                    question_type: QuestionType::Numerical,
                    bloom_level: BloomLevel::Apply,
                    difficulty: Difficulty::Medium,
                    tested_concept_ids: vec!["C01".into()],
                    stem: "Compute NTPs.".into(),
                    payload: QuestionPayload::Numerical {
                        given_data: vec!["L = 3,600 nt".into()],
                        rhai_verification_script:
                            "#{ answer: 3600.0, distractors: [1.0, 2.0, 3.0] }".into(),
                        expected_unit: "NTPs".into(),
                    },
                    options: make_options(0),
                    correct_label: 'A',
                    detailed_explanation: "Step-by-step calculation.".into(),
                },
                audit: dummy_audit(),
            },
            StoredQuestion {
                item: McqItem {
                    id: Uuid::new_v4(),
                    chapter_id: "ch11_transcription".into(),
                    question_type: QuestionType::DataBased,
                    bloom_level: BloomLevel::Analyze,
                    difficulty: Difficulty::Olympiad,
                    tested_concept_ids: vec!["C01".into()],
                    stem: "Which mutant lacks capping?".into(),
                    payload: QuestionPayload::DataBased {
                        table_markdown:
                            "| Case | Cap | PolyA |\n| --- | --- | --- |\n| W | Absent | 200 |"
                                .into(),
                        rhai_verification_script: None,
                    },
                    options: make_options(2),
                    correct_label: 'C',
                    detailed_explanation: "Case W lacks capping.".into(),
                },
                audit: dummy_audit(),
            },
            StoredQuestion {
                item: McqItem {
                    id: Uuid::new_v4(),
                    chapter_id: "ch11_transcription".into(),
                    question_type: QuestionType::MatchFollowing,
                    bloom_level: BloomLevel::Evaluate,
                    difficulty: Difficulty::Hard,
                    tested_concept_ids: vec!["C01".into()],
                    stem: "Match List A with List B:".into(),
                    payload: QuestionPayload::MatchFollowing {
                        list_a: vec!["1. U1".into(), "2. U3".into()],
                        list_b: vec!["P. Nucleolus".into(), "Q. 5' splice".into()],
                    },
                    options: make_options(1),
                    correct_label: 'B',
                    detailed_explanation: "1-Q, 2-P.".into(),
                },
                audit: dummy_audit(),
            },
        ];

        let json_str = render_agririse_json(
            "ch11_transcription",
            &items,
            Some(&pack),
            &AgririseExportOptions {
                course_code: Some("apb 211"),
                topic: Some("Central Dogma: Transcription"),
                exam_type: Some("Practice"),
                difficulty: None,
            },
        )
        .unwrap();

        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        let arr = parsed.as_array().unwrap();
        assert_eq!(arr.len(), 3);

        // Must never start with `q_gen_` (which QuizRepository purges).
        for row in arr {
            let id = row["id"].as_str().unwrap();
            assert!(id.starts_with("qgen_"));
            assert!(!id.starts_with("q_gen_"));
            assert_eq!(row["courseCode"], "APB 211");
            assert_eq!(row["topic"], "Central Dogma: Transcription");
            assert_eq!(row["examType"], "Practice");
            assert_eq!(row["isActive"], true);
            assert_eq!(row["options"].as_array().unwrap().len(), 4);
        }

        // Numerical formatting & index
        assert_eq!(arr[0]["correctIndex"], 0);
        assert!(arr[0]["question"]
            .as_str()
            .unwrap()
            .contains("• L = 3,600 nt"));
        assert!(arr[0]["question"]
            .as_str()
            .unwrap()
            .contains("Expected Unit: NTPs"));
        assert_eq!(arr[0]["explanation"], "Step-by-step calculation.");

        // Olympiad maps safely to Hard in `difficulty` while preserving Olympiad in `citation`
        assert_eq!(arr[1]["correctIndex"], 2);
        assert_eq!(arr[1]["difficulty"], "Hard");
        assert!(arr[1]["citation"].as_str().unwrap().contains("Olympiad"));
        assert!(arr[1]["question"]
            .as_str()
            .unwrap()
            .contains("Data Table:\n\n1) W\n   • Cap: Absent\n   • PolyA: 200"));

        // MatchFollowing formatting preserves multi-line List A / List B
        assert_eq!(arr[2]["correctIndex"], 1);
        assert!(arr[2]["question"]
            .as_str()
            .unwrap()
            .contains("List A:\n1. U1\n2. U3\n\nList B:\nP. Nucleolus"));
    }

    #[test]
    fn malformed_table_falls_back_cleanly_without_losing_data() {
        let raw = "| Bad | Table |\nnot-a-separator\n| A | B |";
        assert_eq!(format_markdown_table_for_mobile(raw), raw);
    }
}
