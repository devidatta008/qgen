use std::fmt::Write as _;

use minijinja::{context, Environment};

use crate::error::Result;
use crate::llm::{LlmProvider, ModelTier};
use crate::schemas::audit::{BlindSolveResult, CriticScore};
use crate::schemas::blueprint::ExamBlueprint;
use crate::schemas::knowledge::ConceptPack;
use crate::schemas::question::{McqItem, QuestionPayload, QuestionType};

/// Gate 3: Deterministic hard-reject checks followed by 5-dimension psychometric LLM scoring.
pub async fn evaluate_item<L: LlmProvider + ?Sized>(
    env: &Environment<'_>,
    llm: &L,
    pack: &ConceptPack,
    blueprint: &ExamBlueprint,
    item: &McqItem,
    blind: &BlindSolveResult,
) -> Result<CriticScore> {
    if let Some(reason) = deterministic_hard_reject_reason(item) {
        return Ok(CriticScore::hard_reject(reason));
    }

    let tmpl = env.get_template("qa_rubric_critic.j2")?;
    let concept_context = format_concept_grounding(pack, &item.tested_concept_ids);
    let item_json = serde_json::to_string_pretty(item)?;

    let user_prompt = tmpl.render(context!(
        concept_context => concept_context,
        item_json => item_json,
        blind_chosen_label => blind.chosen_label.to_string(),
        agrees_with_key => blind.agrees_with_key,
        ambiguity_flag => blind.ambiguity_flag,
        blind_reasoning => &blind.reasoning,
        bloom_level => format!("{:?}", item.bloom_level),
        difficulty => format!("{:?}", item.difficulty),
    ))?;

    let resp = llm
        .generate_structured::<CriticScore>(
            ModelTier::Critic,
            "You are a psychometric exam rubric auditor. Output strictly valid JSON.",
            &user_prompt,
            0.0,
        )
        .await?;

    let mut score = resp.data;
    score.stem_clarity = score.stem_clarity.clamp(0.0, 10.0);
    score.distractor_plausibility = score.distractor_plausibility.clamp(0.0, 10.0);
    score.cognitive_rigor = score.cognitive_rigor.clamp(0.0, 10.0);
    score.syllabus_grounding = score.syllabus_grounding.clamp(0.0, 10.0);
    score.explanation_quality = score.explanation_quality.clamp(0.0, 10.0);
    score.compute_weighted_average(&blueprint.critic_weights);
    Ok(score)
}

pub fn deterministic_hard_reject_reason(item: &McqItem) -> Option<String> {
    for opt in &item.options {
        let lower = opt.text.to_ascii_lowercase();
        let has_both_ab = lower.contains("both a and b")
            || lower.contains("both (a) and (b)")
            || lower.contains("both a & b");
        if has_both_ab {
            return Some(format!(
                "Hard-reject lazy crutch in option {}: '{}'",
                opt.label, opt.text
            ));
        }
        if item.question_type != QuestionType::StatementBased
            && (lower.contains("all of the above")
                || lower.contains("none of the above")
                || lower.contains("all of these")
                || lower.contains("none of these"))
        {
            return Some(format!(
                "Hard-reject lazy crutch outside StatementBased in option {}: '{}'",
                opt.label, opt.text
            ));
        }
    }

    let mut stem_texts = vec![item.stem.as_str()];
    match &item.payload {
        QuestionPayload::AssertionReason { assertion, reason } => {
            stem_texts.push(assertion.as_str());
            stem_texts.push(reason.as_str());
        }
        QuestionPayload::StatementBased { statements } => {
            for s in statements {
                stem_texts.push(s.as_str());
            }
        }
        QuestionPayload::ConceptualCase { scenario: Some(sc) } => {
            stem_texts.push(sc.as_str());
        }
        _ => {}
    }

    let meta_phrases = [
        "according to the text",
        "according to the chapter",
        "according to the passage",
        "as mentioned in",
        "in the chapter",
        "in section ",
        "from the passage",
        "as stated in the text",
        "in the given text",
    ];
    for txt in stem_texts {
        let lower = txt.to_ascii_lowercase();
        for phrase in meta_phrases {
            if lower.contains(phrase) {
                return Some(format!(
                    "Hard-reject source meta-text '{phrase}' detected in stem/payload"
                ));
            }
        }
    }

    if let Some(correct) = item.correct_option() {
        let correct_len = correct.text.trim().chars().count() as f64;
        let distractors: Vec<usize> = item
            .options
            .iter()
            .filter(|o| o.label != item.correct_label)
            .map(|o| o.text.trim().chars().count())
            .collect();
        if !distractors.is_empty() {
            let avg_dist = distractors.iter().sum::<usize>() as f64 / distractors.len() as f64;
            if avg_dist > 0.0 && correct_len > 2.2 * avg_dist {
                return Some(format!(
                    "Hard-reject length giveaway: correct option length ({correct_len:.0}) > 2.2x distractor average ({avg_dist:.1})"
                ));
            }
        }
    }

    None
}

pub fn format_concept_grounding(pack: &ConceptPack, target_ids: &[String]) -> String {
    let mut out = String::new();
    for c in &pack.concepts {
        if target_ids.contains(&c.id) {
            let _ = writeln!(
                &mut out,
                "- {} ({}): {} | Edge cases: {} | Misconceptions: {}",
                c.id,
                c.title,
                c.core_explanation,
                c.edge_cases_and_exceptions.join("; "),
                c.common_misconceptions.join("; ")
            );
        }
    }
    if out.is_empty() {
        for c in pack.concepts.iter().take(5) {
            let _ = writeln!(&mut out, "- {} ({}): {}", c.id, c.title, c.core_explanation);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::schemas::blueprint::{BloomLevel, Difficulty};
    use crate::schemas::question::OptionItem;

    fn base_item(qtype: QuestionType, stem: &str, opts: [&str; 4]) -> McqItem {
        McqItem {
            id: Uuid::new_v4(),
            chapter_id: "ch1".into(),
            question_type: qtype,
            bloom_level: BloomLevel::Analyze,
            difficulty: Difficulty::Hard,
            tested_concept_ids: vec!["C01".into()],
            stem: stem.into(),
            payload: QuestionPayload::ConceptualCase { scenario: None },
            options: [
                OptionItem {
                    label: 'A',
                    text: opts[0].into(),
                    is_correct: true,
                    distractor_misconception: None,
                },
                OptionItem {
                    label: 'B',
                    text: opts[1].into(),
                    is_correct: false,
                    distractor_misconception: Some("M1".into()),
                },
                OptionItem {
                    label: 'C',
                    text: opts[2].into(),
                    is_correct: false,
                    distractor_misconception: Some("M2".into()),
                },
                OptionItem {
                    label: 'D',
                    text: opts[3].into(),
                    is_correct: false,
                    distractor_misconception: Some("M3".into()),
                },
            ],
            correct_label: 'A',
            detailed_explanation: "Derivation".into(),
        }
    }

    #[test]
    fn hard_rejects_lazy_crutches_meta_text_and_length_giveaway() {
        let crutch = base_item(
            QuestionType::ConceptualCase,
            "What happens to K when temperature increases?",
            [
                "K decreases",
                "K increases",
                "K stays constant",
                "All of the above",
            ],
        );
        assert!(deterministic_hard_reject_reason(&crutch).is_some());

        let meta = base_item(
            QuestionType::ConceptualCase,
            "According to the chapter, why is free expansion adiabatic?",
            ["w = 0", "q = 0", "dU > 0", "dT < 0"],
        );
        assert!(deterministic_hard_reject_reason(&meta).is_some());

        let long_giveaway = base_item(
            QuestionType::ConceptualCase,
            "Why does adding inert gas at constant volume not shift equilibrium?",
            [
                "Because the partial pressures and molar concentrations of all reacting gases remain strictly constant despite total pressure rising",
                "Kp increases",
                "Kp decreases",
                "Q rises",
            ],
        );
        assert!(deterministic_hard_reject_reason(&long_giveaway).is_some());

        let clean = base_item(
            QuestionType::ConceptualCase,
            "Adding He at constant volume to an equilibrium mixture:",
            [
                "Leaves partial pressures unchanged",
                "Shifts toward fewer gas moles",
                "Increases the equilibrium constant",
                "Shifts toward more gas moles",
            ],
        );
        assert!(deterministic_hard_reject_reason(&clean).is_none());
    }
}
