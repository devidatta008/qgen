pub mod blind_solver;
pub mod critic;
pub mod dedup;
pub mod math_sandbox;

use minijinja::{context, Environment};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::error::Result;
use crate::llm::{LlmProvider, ModelTier};
use crate::schemas::audit::{
    AuditReport, AuditStatus, BlindSolveResult, CriticScore, MathCheckResult,
};
use crate::schemas::blueprint::{ExamBlueprint, QuestionSlot};
use crate::schemas::knowledge::ConceptPack;
use crate::schemas::question::McqItem;
use crate::storage::Db;
use crate::verification::dedup::{DEFAULT_DEDUP_THRESHOLD, DEFAULT_LEXICAL_DEDUP_THRESHOLD};

pub struct QaContext<'a, L: LlmProvider + ?Sized> {
    pub env: &'a Environment<'a>,
    pub llm: &'a L,
    pub db: &'a Db,
    pub dedup_lock: &'a Mutex<()>,
    pub pack: &'a ConceptPack,
    pub blueprint: &'a ExamBlueprint,
}

/// Run Gates 1–4 with at most 1 Refiner pass (`qa_refiner.j2`) and persist result + checkpoint atomically.
pub async fn verify_and_persist_item<L: LlmProvider + ?Sized>(
    ctx: &QaContext<'_, L>,
    initial_item: McqItem,
    checkpoint: Option<(&str, &QuestionSlot)>,
) -> Result<(McqItem, AuditReport)> {
    let mut item = initial_item;
    let mut refinement_attempts = 0_u8;
    let mut last_math: Option<MathCheckResult>;
    let mut last_blind: Option<BlindSolveResult>;
    let mut last_critic: Option<CriticScore>;

    loop {
        // Gate 1: Sandboxed Rhai Math Check
        let math_res = math_sandbox::verify_item_math(&item);
        last_math = Some(math_res.clone());
        if !math_res.passed {
            warn!(id = %item.id, err = ?math_res.error, "Gate 1 RejectedMath");
            let report = AuditReport {
                math_check: last_math,
                blind_solve: None,
                critic_score: None,
                refinement_attempts,
                final_status: AuditStatus::RejectedMath,
            };
            ctx.db
                .save_question_and_audit(&item, &report, None, checkpoint)
                .await?;
            return Ok((item, report));
        }

        // Gate 2: Independent Blind Solver (key & explanation stripped)
        let blind_res = blind_solver::solve_blind(ctx.env, ctx.llm, &item).await?;
        last_blind = Some(blind_res.clone());
        if !blind_res.agrees_with_key || blind_res.ambiguity_flag {
            if refinement_attempts == 0 {
                let flaw = format!(
                    "Independent Blind Solver chose '{}' (expected '{}', ambiguity={}): {}",
                    blind_res.chosen_label,
                    item.correct_label,
                    blind_res.ambiguity_flag,
                    blind_res.reasoning
                );
                if let Ok(revised) = refine_item(ctx.env, ctx.llm, ctx.pack, &item, &[flaw]).await {
                    item = revised;
                    refinement_attempts = 1;
                    continue;
                }
            }
            warn!(id = %item.id, chosen = %blind_res.chosen_label, expected = %item.correct_label, "Gate 2 RejectedBlindSolve");
            let report = AuditReport {
                math_check: last_math,
                blind_solve: last_blind,
                critic_score: None,
                refinement_attempts,
                final_status: AuditStatus::RejectedBlindSolve,
            };
            ctx.db
                .save_question_and_audit(&item, &report, None, checkpoint)
                .await?;
            return Ok((item, report));
        }

        // Gate 3: Psychometric Rubric Critic (hard-reject rules + weighted average)
        let critic_res =
            critic::evaluate_item(ctx.env, ctx.llm, ctx.pack, ctx.blueprint, &item, &blind_res)
                .await?;
        last_critic = Some(critic_res.clone());

        if critic_res.weighted_average >= ctx.blueprint.critic_threshold {
            break;
        }

        if (6.5..ctx.blueprint.critic_threshold).contains(&critic_res.weighted_average)
            && refinement_attempts == 0
        {
            info!(
                id = %item.id,
                score = critic_res.weighted_average,
                "Gate 3 triggering 1-pass Refiner"
            );
            let flaws = if critic_res.actionable_flaws.is_empty() {
                vec![format!(
                    "Weighted rubric score {:.2} < {:.2}; sharpen distractors and rigor.",
                    critic_res.weighted_average, ctx.blueprint.critic_threshold
                )]
            } else {
                critic_res.actionable_flaws.clone()
            };
            if let Ok(revised) = refine_item(ctx.env, ctx.llm, ctx.pack, &item, &flaws).await {
                item = revised;
                refinement_attempts = 1;
                continue;
            }
        }

        warn!(id = %item.id, score = critic_res.weighted_average, "Gate 3 RejectedCritic");
        let report = AuditReport {
            math_check: last_math,
            blind_solve: last_blind,
            critic_score: last_critic,
            refinement_attempts,
            final_status: AuditStatus::RejectedCritic,
        };
        ctx.db
            .save_question_and_audit(&item, &report, None, checkpoint)
            .await?;
        return Ok((item, report));
    }

    // Gate 4: Semantic Embedding Dedup (or offline lexical Jaccard fallback if MODEL_EMBED is unset)
    if !ctx.llm.has_embed_model() {
        let _guard = ctx.dedup_lock.lock().await;
        let (is_dup, max_sim) = dedup::check_lexical_against_accepted(
            ctx.db,
            &item.chapter_id,
            &item,
            DEFAULT_LEXICAL_DEDUP_THRESHOLD,
        )
        .await?;
        if is_dup {
            warn!(id = %item.id, max_sim, "Gate 4 RejectedDuplicate (lexical fallback)");
            let report = AuditReport {
                math_check: last_math,
                blind_solve: last_blind,
                critic_score: last_critic,
                refinement_attempts,
                final_status: AuditStatus::RejectedDuplicate,
            };
            ctx.db
                .save_question_and_audit(&item, &report, None, checkpoint)
                .await?;
            return Ok((item, report));
        }
        warn!(
            id = %item.id,
            max_sim,
            "MODEL_EMBED is not configured; passed Gate 4 via lexical dedup fallback"
        );
        let report = AuditReport {
            math_check: last_math,
            blind_solve: last_blind,
            critic_score: last_critic,
            refinement_attempts,
            final_status: AuditStatus::Accepted,
        };
        ctx.db
            .save_question_and_audit(&item, &report, None, checkpoint)
            .await?;
        return Ok((item, report));
    }

    let embedding = dedup::compute_item_embedding(ctx.llm, &item).await?;
    let _guard = ctx.dedup_lock.lock().await;
    let (is_dup, max_sim) = dedup::check_against_accepted(
        ctx.db,
        &item.chapter_id,
        &embedding,
        DEFAULT_DEDUP_THRESHOLD,
    )
    .await?;

    if is_dup {
        warn!(id = %item.id, max_sim, "Gate 4 RejectedDuplicate");
        let report = AuditReport {
            math_check: last_math,
            blind_solve: last_blind,
            critic_score: last_critic,
            refinement_attempts,
            final_status: AuditStatus::RejectedDuplicate,
        };
        ctx.db
            .save_question_and_audit(&item, &report, None, checkpoint)
            .await?;
        return Ok((item, report));
    }

    debug!(id = %item.id, max_sim, "Accepted after all 4 QA gates");
    let report = AuditReport {
        math_check: last_math,
        blind_solve: last_blind,
        critic_score: last_critic,
        refinement_attempts,
        final_status: AuditStatus::Accepted,
    };
    ctx.db
        .save_question_and_audit(&item, &report, Some(&embedding), checkpoint)
        .await?;
    Ok((item, report))
}

async fn refine_item<L: LlmProvider + ?Sized>(
    env: &Environment<'_>,
    llm: &L,
    pack: &ConceptPack,
    original: &McqItem,
    flaws: &[String],
) -> Result<McqItem> {
    let tmpl = env.get_template("qa_refiner.j2")?;
    let concept_context = critic::format_concept_grounding(pack, &original.tested_concept_ids);
    let item_json = serde_json::to_string_pretty(original)?;

    let user_prompt = tmpl.render(context!(
        concept_context => concept_context,
        item_json => item_json,
        actionable_flaws => flaws,
    ))?;

    let resp = llm
        .generate_structured::<McqItem>(
            ModelTier::Reasoning,
            "You are revising a flawed MCQ into an exam-grade McqItem JSON.",
            &user_prompt,
            0.2,
        )
        .await?;

    let mut revised = resp.data;
    revised.id = original.id;
    revised.chapter_id = original.chapter_id.clone();
    revised.question_type = original.question_type;
    revised.bloom_level = original.bloom_level;
    revised.difficulty = original.difficulty;
    if revised.tested_concept_ids.is_empty() {
        revised.tested_concept_ids = original.tested_concept_ids.clone();
    }

    revised.validate_structure(Some(&pack.concept_ids()))?;
    Ok(revised)
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use schemars::JsonSchema;
    use serde::de::DeserializeOwned;
    use uuid::Uuid;

    use super::*;
    use crate::blueprint::validate_blueprint;
    use crate::generators::load_prompt_env;
    use crate::llm::{LlmResponse, TokenUsage};
    use crate::schemas::blueprint::{
        BloomLevel, BloomMix, CriticWeights, Difficulty, DifficultyMix, TypeMix,
    };
    use crate::schemas::knowledge::ConceptNode;
    use crate::schemas::question::{OptionItem, QuestionPayload, QuestionType};

    struct NoEmbedMockLlm;

    #[async_trait]
    impl LlmProvider for NoEmbedMockLlm {
        async fn generate_structured<T: DeserializeOwned + JsonSchema>(
            &self,
            _tier: ModelTier,
            _system: &str,
            _user: &str,
            _temperature: f32,
        ) -> Result<LlmResponse<T>> {
            let val = if std::any::type_name::<T>().contains("BlindSolve") {
                serde_json::json!({
                    "chosen_label": "A",
                    "confidence": 0.99,
                    "ambiguity_flag": false,
                    "reasoning": "A is clearly right."
                })
            } else {
                serde_json::to_value(CriticScore {
                    stem_clarity: 9.0,
                    distractor_plausibility: 9.0,
                    cognitive_rigor: 9.0,
                    syllabus_grounding: 9.0,
                    explanation_quality: 9.0,
                    weighted_average: 9.0,
                    actionable_flaws: vec![],
                })?
            };
            Ok(LlmResponse {
                data: serde_json::from_value(val)?,
                usage: TokenUsage::default(),
                model: "no-embed-mock".into(),
            })
        }

        async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>> {
            panic!("embed() must not be called when has_embed_model() is false");
        }

        fn has_embed_model(&self) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn skips_gate4_dedup_cleanly_when_no_embed_model_is_configured() {
        let db = Db::open_in_memory().await.unwrap();
        let env = load_prompt_env(std::path::Path::new("configs/prompts")).unwrap();
        let lock = Mutex::new(());
        let pack = ConceptPack {
            chapter_id: "ch1".into(),
            chapter_title: "T".into(),
            source_hash: "h".into(),
            concepts: vec![ConceptNode {
                id: "C01".into(),
                title: "C1".into(),
                section_ref: "S01".into(),
                core_explanation: "E".into(),
                edge_cases_and_exceptions: vec![],
                common_misconceptions: vec![],
                prerequisite_ids: vec![],
                related_ids: vec![],
            }],
            formulas: vec![],
            causal_links: vec![],
            data_tables: vec![],
        };
        let bp = ExamBlueprint {
            name: "t".into(),
            description: String::new(),
            type_weights: TypeMix {
                numerical: 0.0,
                data_based: 0.0,
                assertion_reason: 0.0,
                statement_based: 0.0,
                conceptual_case: 1.0,
                match_following: 0.0,
            },
            bloom_weights: BloomMix {
                apply: 1.0,
                analyze: 0.0,
                evaluate: 0.0,
            },
            difficulty_weights: DifficultyMix {
                medium: 1.0,
                hard: 0.0,
                olympiad: 0.0,
            },
            critic_threshold: 8.5,
            critic_weights: CriticWeights::default(),
        };
        validate_blueprint(&bp).unwrap();

        let item = McqItem {
            id: Uuid::new_v4(),
            chapter_id: "ch1".into(),
            question_type: QuestionType::ConceptualCase,
            bloom_level: BloomLevel::Apply,
            difficulty: Difficulty::Medium,
            tested_concept_ids: vec!["C01".into()],
            stem: "Self-contained question stem?".into(),
            payload: QuestionPayload::ConceptualCase { scenario: None },
            options: [
                OptionItem {
                    label: 'A',
                    text: "Right answer".into(),
                    is_correct: true,
                    distractor_misconception: None,
                },
                OptionItem {
                    label: 'B',
                    text: "Wrong one".into(),
                    is_correct: false,
                    distractor_misconception: Some("M1".into()),
                },
                OptionItem {
                    label: 'C',
                    text: "Wrong two".into(),
                    is_correct: false,
                    distractor_misconception: Some("M2".into()),
                },
                OptionItem {
                    label: 'D',
                    text: "Wrong three".into(),
                    is_correct: false,
                    distractor_misconception: Some("M3".into()),
                },
            ],
            correct_label: 'A',
            detailed_explanation: "Derivation".into(),
        };
        let ctx = QaContext {
            env: &env,
            llm: &NoEmbedMockLlm,
            db: &db,
            dedup_lock: &lock,
            pack: &pack,
            blueprint: &bp,
        };

        let (_, report) = verify_and_persist_item(&ctx, item, None).await.unwrap();
        assert_eq!(report.final_status, AuditStatus::Accepted);
    }
}
