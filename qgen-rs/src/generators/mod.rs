pub mod typed;

use std::path::Path;

use minijinja::Environment;

use crate::error::{QgenError, Result};
use crate::llm::LlmProvider;
use crate::schemas::blueprint::QuestionSlot;
use crate::schemas::knowledge::ConceptPack;
use crate::schemas::question::{McqItem, QuestionType};
use crate::security::{read_bounded_bytes, MAX_CONFIG_BYTES};

pub fn builtin_prompt(name: &str) -> Option<&'static str> {
    match name {
        "concept_extract.j2" => Some(include_str!("../../configs/prompts/concept_extract.j2")),
        "gen_numerical.j2" => Some(include_str!("../../configs/prompts/gen_numerical.j2")),
        "gen_data_based.j2" => Some(include_str!("../../configs/prompts/gen_data_based.j2")),
        "gen_assertion_reason.j2" => Some(include_str!(
            "../../configs/prompts/gen_assertion_reason.j2"
        )),
        "gen_statement_based.j2" => {
            Some(include_str!("../../configs/prompts/gen_statement_based.j2"))
        }
        "gen_conceptual.j2" => Some(include_str!("../../configs/prompts/gen_conceptual.j2")),
        "gen_match_following.j2" => {
            Some(include_str!("../../configs/prompts/gen_match_following.j2"))
        }
        "qa_blind_solver.j2" => Some(include_str!("../../configs/prompts/qa_blind_solver.j2")),
        "qa_rubric_critic.j2" => Some(include_str!("../../configs/prompts/qa_rubric_critic.j2")),
        "qa_refiner.j2" => Some(include_str!("../../configs/prompts/qa_refiner.j2")),
        _ => None,
    }
}

pub fn read_prompt_or_builtin(prompts_dir: &Path, name: &str) -> Result<String> {
    let path = prompts_dir.join(name);
    if path.exists() {
        let bytes = read_bounded_bytes(&path, MAX_CONFIG_BYTES)?;
        String::from_utf8(bytes)
            .map_err(|e| QgenError::Config(format!("Prompt '{name}' is not valid UTF-8: {e}")))
    } else if let Some(embedded) = builtin_prompt(name) {
        Ok(embedded.to_string())
    } else {
        Err(crate::error::QgenError::NotFound(format!(
            "Prompt template '{name}' not found in {}",
            prompts_dir.display()
        )))
    }
}

pub fn load_prompt_env(prompts_dir: &Path) -> Result<Environment<'static>> {
    let mut env = Environment::new();
    let files = [
        "concept_extract.j2",
        "gen_numerical.j2",
        "gen_data_based.j2",
        "gen_assertion_reason.j2",
        "gen_statement_based.j2",
        "gen_conceptual.j2",
        "gen_match_following.j2",
        "qa_blind_solver.j2",
        "qa_rubric_critic.j2",
        "qa_refiner.j2",
    ];
    for file in files {
        let src = read_prompt_or_builtin(prompts_dir, file)?;
        env.add_template_owned(file.to_string(), src)?;
    }
    Ok(env)
}

pub fn template_for_type(qtype: QuestionType) -> &'static str {
    match qtype {
        QuestionType::Numerical => "gen_numerical.j2",
        QuestionType::DataBased => "gen_data_based.j2",
        QuestionType::AssertionReason => "gen_assertion_reason.j2",
        QuestionType::StatementBased => "gen_statement_based.j2",
        QuestionType::ConceptualCase => "gen_conceptual.j2",
        QuestionType::MatchFollowing => "gen_match_following.j2",
    }
}

pub async fn generate_for_slot<L: LlmProvider + ?Sized>(
    env: &Environment<'_>,
    llm: &L,
    pack: &ConceptPack,
    slot: &QuestionSlot,
) -> Result<McqItem> {
    typed::generate_typed_mcq(env, llm, pack, slot).await
}
