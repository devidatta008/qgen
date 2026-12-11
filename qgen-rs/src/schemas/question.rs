use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{QgenError, Result};
use crate::schemas::blueprint::{BloomLevel, Difficulty};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum QuestionType {
    Numerical,
    DataBased,
    AssertionReason,
    StatementBased,
    MatchFollowing,
    ConceptualCase,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuestionPayload {
    Numerical {
        given_data: Vec<String>,
        rhai_verification_script: String,
        expected_unit: String,
    },
    DataBased {
        table_markdown: String,
        rhai_verification_script: Option<String>,
    },
    AssertionReason {
        assertion: String,
        reason: String,
    },
    StatementBased {
        statements: Vec<String>,
    },
    MatchFollowing {
        list_a: Vec<String>,
        list_b: Vec<String>,
    },
    ConceptualCase {
        scenario: Option<String>,
    },
}

impl QuestionPayload {
    pub fn question_type(&self) -> QuestionType {
        match self {
            Self::Numerical { .. } => QuestionType::Numerical,
            Self::DataBased { .. } => QuestionType::DataBased,
            Self::AssertionReason { .. } => QuestionType::AssertionReason,
            Self::StatementBased { .. } => QuestionType::StatementBased,
            Self::MatchFollowing { .. } => QuestionType::MatchFollowing,
            Self::ConceptualCase { .. } => QuestionType::ConceptualCase,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct OptionItem {
    pub label: char,
    pub text: String,
    pub is_correct: bool,
    pub distractor_misconception: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DistractorRationale {
    pub label: char,
    pub misconception: String,
    pub explanation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct McqItem {
    pub id: Uuid,
    pub chapter_id: String,
    pub question_type: QuestionType,
    pub bloom_level: BloomLevel,
    pub difficulty: Difficulty,
    pub tested_concept_ids: Vec<String>,
    pub stem: String,
    pub payload: QuestionPayload,
    pub options: [OptionItem; 4],
    pub correct_label: char,
    pub detailed_explanation: String,
}

impl McqItem {
    pub fn correct_option(&self) -> Option<&OptionItem> {
        self.options.iter().find(|o| o.label == self.correct_label)
    }

    pub fn distractor_rationales(&self) -> Vec<DistractorRationale> {
        self.options
            .iter()
            .filter(|o| !o.is_correct)
            .map(|o| DistractorRationale {
                label: o.label,
                misconception: o.distractor_misconception.clone().unwrap_or_default(),
                explanation: self.detailed_explanation.clone(),
            })
            .collect()
    }

    /// Enforce payload alignment, A..D ordering, single answer key, and mandatory distractor rationales.
    pub fn validate_structure(&self, valid_concept_ids: Option<&HashSet<&str>>) -> Result<()> {
        if self.stem.trim().is_empty() {
            return Err(QgenError::SchemaValidation(
                "McqItem stem must not be empty".to_string(),
            ));
        }
        if self.detailed_explanation.trim().is_empty() {
            return Err(QgenError::SchemaValidation(
                "McqItem detailed_explanation must not be empty".to_string(),
            ));
        }
        if self.payload.question_type() != self.question_type {
            return Err(QgenError::SchemaValidation(format!(
                "question_type {:?} does not match payload {:?}",
                self.question_type,
                self.payload.question_type()
            )));
        }
        if self.tested_concept_ids.is_empty() {
            return Err(QgenError::SchemaValidation(
                "tested_concept_ids must not be empty".to_string(),
            ));
        }
        if let Some(valid) = valid_concept_ids {
            for cid in &self.tested_concept_ids {
                if !valid.contains(cid.as_str()) {
                    return Err(QgenError::SchemaValidation(format!(
                        "tested_concept_id '{cid}' does not exist in ConceptPack"
                    )));
                }
            }
        }

        let expected_labels = ['A', 'B', 'C', 'D'];
        let mut correct_count = 0usize;
        for (idx, opt) in self.options.iter().enumerate() {
            if opt.label != expected_labels[idx] {
                return Err(QgenError::SchemaValidation(format!(
                    "Option {idx} must have label '{}', found '{}'",
                    expected_labels[idx], opt.label
                )));
            }
            if opt.text.trim().is_empty() {
                return Err(QgenError::SchemaValidation(format!(
                    "Option '{}' text must not be empty",
                    opt.label
                )));
            }
            if opt.is_correct {
                correct_count += 1;
                if opt.label != self.correct_label {
                    return Err(QgenError::SchemaValidation(format!(
                        "Option '{}' has is_correct=true but correct_label='{}'",
                        opt.label, self.correct_label
                    )));
                }
            } else if opt
                .distractor_misconception
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                return Err(QgenError::SchemaValidation(format!(
                    "Distractor option '{}' must specify a non-empty distractor_misconception",
                    opt.label
                )));
            }
        }

        if correct_count != 1 {
            return Err(QgenError::SchemaValidation(format!(
                "Exactly 1 option must have is_correct=true, found {correct_count}"
            )));
        }

        match &self.payload {
            QuestionPayload::StatementBased { statements }
                if !(2..=4).contains(&statements.len()) =>
            {
                return Err(QgenError::SchemaValidation(format!(
                    "StatementBased payload must have 2..=4 statements, found {}",
                    statements.len()
                )));
            }
            QuestionPayload::MatchFollowing { list_a, list_b }
                if list_a.is_empty() || list_b.is_empty() =>
            {
                return Err(QgenError::SchemaValidation(
                    "MatchFollowing lists must not be empty".to_string(),
                ));
            }
            QuestionPayload::AssertionReason { assertion, reason }
                if assertion.trim().is_empty() || reason.trim().is_empty() =>
            {
                return Err(QgenError::SchemaValidation(
                    "AssertionReason assertion and reason must not be empty".to_string(),
                ));
            }
            _ => {}
        }

        Ok(())
    }
}
