use std::fmt::Write as _;

use minijinja::{context, Environment};
use uuid::Uuid;

use crate::error::Result;
use crate::generators::template_for_type;
use crate::ingestion::markdown::format_table_markdown;
use crate::llm::{LlmProvider, ModelTier};
use crate::schemas::blueprint::QuestionSlot;
use crate::schemas::knowledge::ConceptPack;
use crate::schemas::question::McqItem;

pub(crate) const SHARED_RULES: &str = "\
GLOBAL RIGOR RULES:
- Self-contained stem: NEVER refer to 'the chapter', 'the text', 'section 2', or 'as mentioned above'. Use LaTeX $...$ for math.
- Cognitive rigor: Target the exact BloomLevel and Difficulty specified. Do NOT ask trivial definition recall.
- Valid concept grounding: `tested_concept_ids` MUST contain only IDs from the provided ConceptPack (e.g. 'C01').
- Options A..D: Exactly 4 options labeled 'A', 'B', 'C', 'D' in order, with exactly ONE `is_correct: true` matching `correct_label`.
- Balanced lengths: Keep correct option length similar to distractors (never > 2.0x average distractor length).
- No lazy crutches: NEVER use 'All of the above', 'None of the above', or 'Both A and B'.
- Mandatory distractor rationales: Every incorrect option MUST set `distractor_misconception` explaining the exact student error.
- Detailed explanation: Show step-by-step derivation AND explain why every distractor fails.";

pub async fn generate_typed_mcq<L: LlmProvider + ?Sized>(
    env: &Environment<'_>,
    llm: &L,
    pack: &ConceptPack,
    slot: &QuestionSlot,
) -> Result<McqItem> {
    let tmpl_name = template_for_type(slot.question_type);
    let tmpl = env.get_template(tmpl_name)?;

    let slot_context = build_slot_context(pack, slot);
    let user_prompt = tmpl.render(context!(
        shared_rules => SHARED_RULES,
        slot_context => slot_context,
    ))?;

    let resp = llm
        .generate_structured::<McqItem>(
            ModelTier::Reasoning,
            "You are an expert STEM exam author outputting strictly valid McqItem JSON.",
            &user_prompt,
            0.35,
        )
        .await?;

    let mut item = resp.data;
    if item.id.is_nil() {
        item.id = Uuid::new_v4();
    }
    item.chapter_id = pack.chapter_id.clone();
    item.question_type = slot.question_type;
    item.bloom_level = slot.bloom_level;
    item.difficulty = slot.difficulty;

    if item.tested_concept_ids.is_empty() {
        item.tested_concept_ids = slot.target_concept_ids.clone();
    }

    let valid_ids = pack.concept_ids();
    item.validate_structure(Some(&valid_ids))?;

    Ok(item)
}

fn build_slot_context(pack: &ConceptPack, slot: &QuestionSlot) -> String {
    let mut out = String::new();
    let _ = writeln!(
        &mut out,
        "SLOT ASSIGNMENT:\n- chapter_id: {}\n- chapter_title: {}\n- bloom_level: {:?}\n- difficulty: {:?}\n- target_concept_ids: {}",
        pack.chapter_id,
        pack.chapter_title,
        slot.bloom_level,
        slot.difficulty,
        slot.target_concept_ids.join(", ")
    );
    if let Some(hint) = &slot.focus_hint {
        let _ = writeln!(&mut out, "- focus_hint: {hint}");
    }

    let _ = writeln!(&mut out, "\nAVAILABLE CONCEPTS (valid tested_concept_ids):");
    for c in &pack.concepts {
        let marker = if slot.target_concept_ids.contains(&c.id) {
            " [PRIMARY TARGET]"
        } else {
            ""
        };
        let _ = writeln!(
            &mut out,
            "- {}{}: {} — {}",
            c.id, marker, c.title, c.core_explanation
        );
        if !c.edge_cases_and_exceptions.is_empty() {
            let _ = writeln!(
                &mut out,
                "  Edge cases: {}",
                c.edge_cases_and_exceptions.join("; ")
            );
        }
        if !c.common_misconceptions.is_empty() {
            let _ = writeln!(
                &mut out,
                "  Misconceptions: {}",
                c.common_misconceptions.join("; ")
            );
        }
    }

    if !pack.formulas.is_empty() {
        let _ = writeln!(&mut out, "\nFORMULAS:");
        for f in &pack.formulas {
            let vars: Vec<String> = f
                .variables_with_units
                .iter()
                .map(|v| format!("{}={} ({})", v.symbol, v.meaning, v.unit))
                .collect();
            let _ = writeln!(
                &mut out,
                "- {}: ${}$ | Vars: {} | Validity: {}",
                f.id,
                f.latex,
                vars.join(", "),
                f.validity_conditions.join("; ")
            );
        }
    }

    if !pack.causal_links.is_empty() {
        let _ = writeln!(&mut out, "\nCAUSAL LINKS:");
        for l in &pack.causal_links {
            let _ = writeln!(
                &mut out,
                "- Cause: {} -> Effect: {} | Mechanism: {} | Necessary&Sufficient: {}",
                l.cause, l.effect, l.mechanism, l.is_necessary_and_sufficient
            );
        }
    }

    if !pack.data_tables.is_empty() {
        let _ = writeln!(&mut out, "\nDATA TABLES:");
        for t in &pack.data_tables {
            let _ = writeln!(&mut out, "\n[{}]\n{}", t.id, format_table_markdown(t));
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use async_trait::async_trait;
    use schemars::JsonSchema;
    use serde::de::DeserializeOwned;

    use super::*;
    use crate::generators::load_prompt_env;
    use crate::llm::{LlmResponse, TokenUsage};
    use crate::schemas::blueprint::{BloomLevel, Difficulty};
    use crate::schemas::knowledge::ConceptNode;
    use crate::schemas::question::{OptionItem, QuestionPayload, QuestionType};

    struct MockGenLlm {
        bad_concept_id: bool,
    }

    #[async_trait]
    impl LlmProvider for MockGenLlm {
        async fn generate_structured<T: DeserializeOwned + JsonSchema>(
            &self,
            _tier: ModelTier,
            _system: &str,
            _user: &str,
            _temperature: f32,
        ) -> Result<LlmResponse<T>> {
            let cid = if self.bad_concept_id { "C99" } else { "C01" };
            let item = McqItem {
                id: Uuid::nil(),
                chapter_id: "ignored".into(),
                question_type: QuestionType::Numerical,
                bloom_level: BloomLevel::Apply,
                difficulty: Difficulty::Hard,
                tested_concept_ids: vec![cid.into()],
                stem: "An ideal gas absorbs 250 J of heat and does 100 J of work on its surroundings. Calculate ΔU.".into(),
                payload: QuestionPayload::Numerical {
                    given_data: vec!["q = +250 J".into(), "w = -100 J".into()],
                    rhai_verification_script: "let q = 250.0; let w = -100.0; #{ answer: q + w, distractors: [350.0, -150.0, 100.0] }".into(),
                    expected_unit: "J".into(),
                },
                options: [
                    OptionItem { label: 'A', text: "150 J".into(), is_correct: true, distractor_misconception: None },
                    OptionItem { label: 'B', text: "350 J".into(), is_correct: false, distractor_misconception: Some("Added |w|".into()) },
                    OptionItem { label: 'C', text: "-150 J".into(), is_correct: false, distractor_misconception: Some("Flipped sign".into()) },
                    OptionItem { label: 'D', text: "100 J".into(), is_correct: false, distractor_misconception: Some("Used work directly".into()) },
                ],
                correct_label: 'A',
                detailed_explanation: "ΔU = q + w = 250 - 100 = 150 J".into(),
            };
            let data = serde_json::from_value(serde_json::to_value(item)?)?;
            Ok(LlmResponse {
                data,
                usage: TokenUsage::default(),
                model: "mock-reasoning".into(),
            })
        }

        async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>> {
            Ok(vec![])
        }
    }

    fn test_pack() -> ConceptPack {
        ConceptPack {
            chapter_id: "ch_thermo".into(),
            chapter_title: "Thermodynamics".into(),
            source_hash: "h".into(),
            concepts: vec![ConceptNode {
                id: "C01".into(),
                title: "First Law".into(),
                section_ref: "S01".into(),
                core_explanation: "ΔU = q + w".into(),
                edge_cases_and_exceptions: vec![],
                common_misconceptions: vec![],
                prerequisite_ids: vec![],
                related_ids: vec![],
            }],
            formulas: vec![],
            causal_links: vec![],
            data_tables: vec![],
        }
    }

    #[tokio::test]
    async fn typed_generator_enforces_valid_concept_ids_and_templates_load() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let env = load_prompt_env(&root.join("configs/prompts")).unwrap();
        let pack = test_pack();
        let slot = QuestionSlot {
            slot_index: 0,
            question_type: QuestionType::Numerical,
            bloom_level: BloomLevel::Apply,
            difficulty: Difficulty::Hard,
            target_concept_ids: vec!["C01".into()],
            target_formula_ids: vec![],
            target_table_ids: vec![],
            focus_hint: None,
        };

        let ok_item = generate_typed_mcq(
            &env,
            &MockGenLlm {
                bad_concept_id: false,
            },
            &pack,
            &slot,
        )
        .await
        .unwrap();
        assert_eq!(ok_item.chapter_id, "ch_thermo");
        assert!(!ok_item.id.is_nil());

        let err = generate_typed_mcq(
            &env,
            &MockGenLlm {
                bad_concept_id: true,
            },
            &pack,
            &slot,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("C99"));
    }
}
