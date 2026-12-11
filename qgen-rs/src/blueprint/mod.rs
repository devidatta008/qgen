pub mod planner;

use std::path::Path;

use crate::error::{QgenError, Result};
use crate::ingestion::sha256_hex;
use crate::schemas::blueprint::ExamBlueprint;
use crate::security::{read_bounded_bytes, MAX_CONFIG_BYTES};

pub fn load_blueprint(path: &Path) -> Result<ExamBlueprint> {
    let raw = if path.exists() {
        let bytes = read_bounded_bytes(path, MAX_CONFIG_BYTES)?;
        String::from_utf8(bytes)
            .map_err(|e| QgenError::Blueprint(format!("Blueprint is not valid UTF-8: {e}")))?
    } else {
        match path.to_string_lossy().trim() {
            "default_exam" | "default_exam.toml" => {
                include_str!("../../configs/blueprints/default_exam.toml").to_string()
            }
            "stem_rigorous" | "stem_rigorous.toml" => {
                include_str!("../../configs/blueprints/stem_rigorous.toml").to_string()
            }
            _ => {
                return Err(QgenError::NotFound(format!(
                    "Blueprint TOML not found: {} (and not a built-in preset: default_exam, stem_rigorous)",
                    path.display()
                )));
            }
        }
    };
    let bp: ExamBlueprint = toml::from_str(&raw)?;
    validate_blueprint(&bp)?;
    Ok(bp)
}

pub fn blueprint_hash(bp: &ExamBlueprint) -> Result<String> {
    let bytes = serde_json::to_vec(bp)?;
    Ok(sha256_hex(&bytes))
}

pub fn validate_blueprint(bp: &ExamBlueprint) -> Result<()> {
    let type_sum = bp.type_weights.numerical
        + bp.type_weights.data_based
        + bp.type_weights.assertion_reason
        + bp.type_weights.statement_based
        + bp.type_weights.conceptual_case
        + bp.type_weights.match_following;
    let bloom_sum = bp.bloom_weights.apply + bp.bloom_weights.analyze + bp.bloom_weights.evaluate;
    let diff_sum =
        bp.difficulty_weights.medium + bp.difficulty_weights.hard + bp.difficulty_weights.olympiad;

    if type_sum <= 0.0 || bloom_sum <= 0.0 || diff_sum <= 0.0 {
        return Err(QgenError::Blueprint(
            "Blueprint weight groups must each have positive sum".to_string(),
        ));
    }
    if !(5.0..=10.0).contains(&bp.critic_threshold) {
        return Err(QgenError::Blueprint(format!(
            "critic_threshold {} must be in 5.0..=10.0",
            bp.critic_threshold
        )));
    }
    Ok(())
}
