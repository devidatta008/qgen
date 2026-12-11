use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::schemas::blueprint::CriticWeights;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct MathCheckResult {
    pub passed: bool,
    pub computed_value: Option<f64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct BlindSolveResult {
    pub chosen_label: char,
    #[serde(default)]
    pub confidence: f32,
    pub agrees_with_key: bool,
    pub ambiguity_flag: bool,
    pub reasoning: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct CriticScore {
    pub stem_clarity: f32,
    pub distractor_plausibility: f32,
    pub cognitive_rigor: f32,
    pub syllabus_grounding: f32,
    pub explanation_quality: f32,
    pub weighted_average: f32,
    pub actionable_flaws: Vec<String>,
}

impl CriticScore {
    pub fn compute_weighted_average(&mut self, weights: &CriticWeights) {
        let sum_w = weights.stem_clarity
            + weights.distractor_plausibility
            + weights.cognitive_rigor
            + weights.syllabus_grounding
            + weights.explanation_quality;
        if sum_w <= f32::EPSILON {
            self.weighted_average = 0.0;
            return;
        }
        self.weighted_average = (self.stem_clarity * weights.stem_clarity
            + self.distractor_plausibility * weights.distractor_plausibility
            + self.cognitive_rigor * weights.cognitive_rigor
            + self.syllabus_grounding * weights.syllabus_grounding
            + self.explanation_quality * weights.explanation_quality)
            / sum_w;
    }

    pub fn hard_reject(reason: impl Into<String>) -> Self {
        Self {
            stem_clarity: 0.0,
            distractor_plausibility: 0.0,
            cognitive_rigor: 0.0,
            syllabus_grounding: 0.0,
            explanation_quality: 0.0,
            weighted_average: 0.0,
            actionable_flaws: vec![reason.into()],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum AuditStatus {
    Accepted,
    RejectedMath,
    RejectedBlindSolve,
    RejectedCritic,
    RejectedDuplicate,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AuditReport {
    pub math_check: Option<MathCheckResult>,
    pub blind_solve: Option<BlindSolveResult>,
    pub critic_score: Option<CriticScore>,
    pub refinement_attempts: u8,
    pub final_status: AuditStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TelemetrySummary {
    pub total_attempted: usize,
    pub accepted: usize,
    pub rejected_math: usize,
    pub rejected_blind_solve: usize,
    pub rejected_critic: usize,
    pub rejected_duplicate: usize,
    pub acceptance_rate: f64,
    pub total_cost_usd: f64,
    pub cost_per_accepted_usd: Option<f64>,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
}
