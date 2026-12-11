use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::schemas::question::QuestionType;

/// High-rigor blueprints intentionally exclude `Remember`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum BloomLevel {
    Apply,
    Analyze,
    Evaluate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum Difficulty {
    Medium,
    Hard,
    Olympiad,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExamBlueprint {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub type_weights: TypeMix,
    pub bloom_weights: BloomMix,
    pub difficulty_weights: DifficultyMix,
    #[serde(default = "default_critic_threshold")]
    pub critic_threshold: f32,
    #[serde(default)]
    pub critic_weights: CriticWeights,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TypeMix {
    pub numerical: f32,
    pub data_based: f32,
    pub assertion_reason: f32,
    pub statement_based: f32,
    pub conceptual_case: f32,
    pub match_following: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct BloomMix {
    pub apply: f32,
    pub analyze: f32,
    pub evaluate: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DifficultyMix {
    pub medium: f32,
    pub hard: f32,
    pub olympiad: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CriticWeights {
    pub stem_clarity: f32,
    pub distractor_plausibility: f32,
    pub cognitive_rigor: f32,
    pub syllabus_grounding: f32,
    pub explanation_quality: f32,
}

impl Default for CriticWeights {
    fn default() -> Self {
        Self {
            stem_clarity: 0.20,
            distractor_plausibility: 0.25,
            cognitive_rigor: 0.25,
            syllabus_grounding: 0.15,
            explanation_quality: 0.15,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct QuestionSlot {
    pub slot_index: usize,
    pub question_type: QuestionType,
    pub bloom_level: BloomLevel,
    pub difficulty: Difficulty,
    pub target_concept_ids: Vec<String>,
    pub target_formula_ids: Vec<String>,
    pub target_table_ids: Vec<String>,
    pub focus_hint: Option<String>,
}

fn default_critic_threshold() -> f32 {
    8.5
}
