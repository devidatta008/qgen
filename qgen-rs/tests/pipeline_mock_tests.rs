use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use qgen_rs::config::AppConfig;
use qgen_rs::error::Result;
use qgen_rs::knowledge::extractor::{ConceptLinkPatch, CrossLinkOutput, WindowExtraction};
use qgen_rs::llm::{LlmProvider, LlmResponse, ModelTier, TokenUsage};
use qgen_rs::pipeline::{generate_and_verify, run_full_pipeline};
use qgen_rs::schemas::audit::CriticScore;
use qgen_rs::schemas::blueprint::{BloomLevel, Difficulty};
use qgen_rs::schemas::knowledge::{CausalLink, ConceptNode, FormulaSpec, VariableUnit};
use qgen_rs::schemas::question::{McqItem, OptionItem, QuestionPayload, QuestionType};
use qgen_rs::storage::Db;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::Serialize;
use uuid::Uuid;

#[derive(Serialize)]
struct BlindWire {
    chosen_label: char,
    confidence: f32,
    ambiguity_flag: bool,
    reasoning: String,
}

struct MockPipelineLlm {
    calls: AtomicUsize,
}

impl MockPipelineLlm {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LlmProvider for MockPipelineLlm {
    async fn generate_structured<T: DeserializeOwned + JsonSchema>(
        &self,
        _tier: ModelTier,
        system: &str,
        user: &str,
        _temperature: f32,
    ) -> Result<LlmResponse<T>> {
        self.calls.fetch_add(1, Ordering::SeqCst);

        let value = if user.contains("Extract deep, exam-rigorous conceptual knowledge") {
            serde_json::to_value(WindowExtraction {
                concepts: vec![
                    ConceptNode {
                        id: "C01".into(),
                        title: "First Law of Thermodynamics".into(),
                        section_ref: "S02".into(),
                        core_explanation: "Energy conservation ΔU = q + w".into(),
                        edge_cases_and_exceptions: vec!["Free expansion into vacuum has w=0".into()],
                        common_misconceptions: vec!["Sign convention confusion".into()],
                        prerequisite_ids: vec![],
                        related_ids: vec![],
                    },
                    ConceptNode {
                        id: "C02".into(),
                        title: "Gibbs Free Energy and Equilibrium".into(),
                        section_ref: "S03".into(),
                        core_explanation: "Spontaneity criterion ΔG = ΔH - TΔS".into(),
                        edge_cases_and_exceptions: vec![
                            "Thermodynamic favorability vs reaction rate".into(),
                        ],
                        common_misconceptions: vec!["Confusing kinetics with ΔG".into()],
                        prerequisite_ids: vec!["C01".into()],
                        related_ids: vec![],
                    },
                ],
                formulas: vec![FormulaSpec {
                    id: "F01".into(),
                    latex: r"\Delta U = q + w".into(),
                    variables_with_units: vec![VariableUnit {
                        symbol: "U".into(),
                        meaning: "Internal energy".into(),
                        unit: "J".into(),
                    }],
                    validity_conditions: vec!["Closed system".into()],
                }],
                causal_links: vec![CausalLink {
                    cause: "Exothermic reaction heated".into(),
                    effect: "Equilibrium constant K decreases".into(),
                    mechanism: "van 't Hoff shifts equilibrium toward reactants".into(),
                    is_necessary_and_sufficient: false,
                }],
            })?
        } else if user.contains("ConceptNodes below") {
            serde_json::to_value(CrossLinkOutput {
                links: vec![ConceptLinkPatch {
                    concept_id: "C02".into(),
                    prerequisite_ids: vec!["C01".into()],
                    related_ids: vec![],
                }],
                causal_links: vec![],
            })?
        } else if user.contains("ARCHETYPE RULES (Numerical)") {
            // Slot with C01 [PRIMARY TARGET] passes math; C02 [PRIMARY TARGET] intentionally fails Gate 1.
            if user.contains("C01 [PRIMARY TARGET]") {
                serde_json::to_value(McqItem {
                    id: Uuid::new_v4(),
                    chapter_id: "thermo_01".into(),
                    question_type: QuestionType::Numerical,
                    bloom_level: BloomLevel::Apply,
                    difficulty: Difficulty::Hard,
                    tested_concept_ids: vec!["C01".into()],
                    stem: "NUM_ACCEPT: A closed ideal gas absorbs 250 J and performs 100 J work. Find ΔU.".into(),
                    payload: QuestionPayload::Numerical {
                        given_data: vec!["q = +250 J".into(), "w = -100 J".into()],
                        rhai_verification_script: "let q = 250.0; let w = -100.0; #{ answer: q + w, distractors: [350.0, -150.0, 100.0] }".into(),
                        expected_unit: "J".into(),
                    },
                    options: [
                        OptionItem { label: 'A', text: "150 J".into(), is_correct: true, distractor_misconception: None },
                        OptionItem { label: 'B', text: "350 J".into(), is_correct: false, distractor_misconception: Some("Added |w|".into()) },
                        OptionItem { label: 'C', text: "-150 J".into(), is_correct: false, distractor_misconception: Some("Reversed sign".into()) },
                        OptionItem { label: 'D', text: "100 J".into(), is_correct: false, distractor_misconception: Some("Confused w with ΔU".into()) },
                    ],
                    correct_label: 'A',
                    detailed_explanation: "ΔU = q + w = 250 - 100 = 150 J.".into(),
                })?
            } else {
                serde_json::to_value(McqItem {
                    id: Uuid::new_v4(),
                    chapter_id: "thermo_01".into(),
                    question_type: QuestionType::Numerical,
                    bloom_level: BloomLevel::Apply,
                    difficulty: Difficulty::Hard,
                    tested_concept_ids: vec!["C02".into()],
                    stem: "NUM_BAD_MATH: Compute ΔG at 300 K.".into(),
                    payload: QuestionPayload::Numerical {
                        given_data: vec!["ΔH = -50 kJ".into()],
                        rhai_verification_script:
                            "#{ answer: 999.0, distractors: [10.0, 20.0, 30.0] }".into(),
                        expected_unit: "kJ".into(),
                    },
                    options: [
                        OptionItem {
                            label: 'A',
                            text: "42.0 kJ".into(),
                            is_correct: true,
                            distractor_misconception: None,
                        },
                        OptionItem {
                            label: 'B',
                            text: "10.0 kJ".into(),
                            is_correct: false,
                            distractor_misconception: Some("M1".into()),
                        },
                        OptionItem {
                            label: 'C',
                            text: "20.0 kJ".into(),
                            is_correct: false,
                            distractor_misconception: Some("M2".into()),
                        },
                        OptionItem {
                            label: 'D',
                            text: "30.0 kJ".into(),
                            is_correct: false,
                            distractor_misconception: Some("M3".into()),
                        },
                    ],
                    correct_label: 'A',
                    detailed_explanation: "Broken arithmetic test case.".into(),
                })?
            }
        } else if user.contains("ARCHETYPE RULES (ConceptualCase)") {
            serde_json::to_value(McqItem {
                id: Uuid::new_v4(),
                chapter_id: "thermo_01".into(),
                question_type: QuestionType::ConceptualCase,
                bloom_level: BloomLevel::Evaluate,
                difficulty: Difficulty::Hard,
                tested_concept_ids: vec!["C01".into()],
                stem: "BLIND_FAIL: Evaluate isothermal expansion of a real gas.".into(),
                payload: QuestionPayload::ConceptualCase { scenario: None },
                options: [
                    OptionItem {
                        label: 'A',
                        text: "Internal energy stays zero".into(),
                        is_correct: true,
                        distractor_misconception: None,
                    },
                    OptionItem {
                        label: 'B',
                        text: "Internal energy increases".into(),
                        is_correct: false,
                        distractor_misconception: Some("Real gas potential".into()),
                    },
                    OptionItem {
                        label: 'C',
                        text: "Work equals zero".into(),
                        is_correct: false,
                        distractor_misconception: Some("Free expansion".into()),
                    },
                    OptionItem {
                        label: 'D',
                        text: "Entropy decreases".into(),
                        is_correct: false,
                        distractor_misconception: Some("Reversibility".into()),
                    },
                ],
                correct_label: 'A',
                detailed_explanation: "Intentional blind solver mismatch case.".into(),
            })?
        } else if user.contains("ARCHETYPE RULES (StatementBased)") {
            serde_json::to_value(McqItem {
                id: Uuid::new_v4(),
                chapter_id: "thermo_01".into(),
                question_type: QuestionType::StatementBased,
                bloom_level: BloomLevel::Analyze,
                difficulty: Difficulty::Hard,
                tested_concept_ids: vec!["C01".into(), "C02".into()],
                stem: "STMT_DRAFT_NEEDING_WORK: Evaluate the following statements about free expansion:".into(),
                payload: QuestionPayload::StatementBased {
                    statements: vec![
                        "I. Work done against vacuum is zero.".into(),
                        "II. Ideal gas internal energy change is zero.".into(),
                        "III. Enthalpy change for a real gas is necessarily zero.".into(),
                    ],
                },
                options: [
                    OptionItem {
                        label: 'A',
                        text: "I and II only".into(),
                        is_correct: true,
                        distractor_misconception: None,
                    },
                    OptionItem {
                        label: 'B',
                        text: "II and III only".into(),
                        is_correct: false,
                        distractor_misconception: Some("Real gas ignores intermolecular U".into()),
                    },
                    OptionItem {
                        label: 'C',
                        text: "I and III only".into(),
                        is_correct: false,
                        distractor_misconception: Some("Forgot Joule-Thomson effect".into()),
                    },
                    OptionItem {
                        label: 'D',
                        text: "I, II, and III".into(),
                        is_correct: false,
                        distractor_misconception: Some("Overgeneralized ideal gas rule".into()),
                    },
                ],
                correct_label: 'A',
                detailed_explanation: "I and II hold for ideal gases; III fails for real gases."
                    .into(),
            })?
        } else if user.contains("ARCHETYPE RULES (AssertionReason)") {
            serde_json::to_value(McqItem {
                id: Uuid::new_v4(),
                chapter_id: "thermo_01".into(),
                question_type: QuestionType::AssertionReason,
                bloom_level: BloomLevel::Analyze,
                difficulty: Difficulty::Medium,
                tested_concept_ids: vec!["C01".into()],
                stem: "DUP_CANDIDATE: Consider the thermodynamic assertion and reason:".into(),
                payload: QuestionPayload::AssertionReason {
                    assertion: "Heating an exothermic equilibrium decreases K.".into(),
                    reason: "The van 't Hoff slope is positive for exothermic reactions.".into(),
                },
                options: [
                    OptionItem {
                        label: 'A',
                        text: "Both A and R true, R explains A".into(),
                        is_correct: true,
                        distractor_misconception: None,
                    },
                    OptionItem {
                        label: 'B',
                        text: "Both A and R true, R does not explain A".into(),
                        is_correct: false,
                        distractor_misconception: Some("Missed van 't Hoff causality".into()),
                    },
                    OptionItem {
                        label: 'C',
                        text: "A true, R false".into(),
                        is_correct: false,
                        distractor_misconception: Some("Sign error on van 't Hoff".into()),
                    },
                    OptionItem {
                        label: 'D',
                        text: "A false, R true".into(),
                        is_correct: false,
                        distractor_misconception: Some("Reversed Le Chatelier".into()),
                    },
                ],
                correct_label: 'A',
                detailed_explanation: "Both statements hold and follow directly from van 't Hoff."
                    .into(),
            })?
        } else if system.contains("revising a flawed MCQ") {
            let new_stem = if user.contains("STMT_DRAFT_NEEDING_WORK") {
                "STMT_REFINED_READY: Which statements hold for isothermal expansion of an ideal gas into vacuum?"
            } else {
                "BLIND_FAIL_STILL_BROKEN: Evaluate isothermal expansion of a real gas."
            };
            let qtype = if user.contains("STMT_DRAFT_NEEDING_WORK") {
                QuestionType::StatementBased
            } else {
                QuestionType::ConceptualCase
            };
            let payload = if qtype == QuestionType::StatementBased {
                QuestionPayload::StatementBased {
                    statements: vec![
                        "I. Work w equals zero.".into(),
                        "II. Internal energy change ΔU equals zero.".into(),
                        "III. Real gases always satisfy ΔH = 0.".into(),
                    ],
                }
            } else {
                QuestionPayload::ConceptualCase { scenario: None }
            };
            serde_json::to_value(McqItem {
                id: Uuid::new_v4(),
                chapter_id: "thermo_01".into(),
                question_type: qtype,
                bloom_level: BloomLevel::Analyze,
                difficulty: Difficulty::Hard,
                tested_concept_ids: vec!["C01".into()],
                stem: new_stem.into(),
                payload,
                options: [
                    OptionItem {
                        label: 'A',
                        text: "I and II only".into(),
                        is_correct: true,
                        distractor_misconception: None,
                    },
                    OptionItem {
                        label: 'B',
                        text: "II and III only".into(),
                        is_correct: false,
                        distractor_misconception: Some("M1".into()),
                    },
                    OptionItem {
                        label: 'C',
                        text: "I and III only".into(),
                        is_correct: false,
                        distractor_misconception: Some("M2".into()),
                    },
                    OptionItem {
                        label: 'D',
                        text: "I, II, and III".into(),
                        is_correct: false,
                        distractor_misconception: Some("M3".into()),
                    },
                ],
                correct_label: 'A',
                detailed_explanation: "Refined explanation verifying each option.".into(),
            })?
        } else if system.contains("independent STEM exam solver") {
            let chosen = if user.contains("BLIND_FAIL") {
                'B'
            } else {
                'A'
            };
            serde_json::to_value(BlindWire {
                chosen_label: chosen,
                confidence: 0.95,
                ambiguity_flag: false,
                reasoning: format!("Derived option {chosen}."),
            })?
        } else if system.contains("psychometric exam rubric auditor") {
            let score = if user.contains("STMT_DRAFT_NEEDING_WORK") {
                CriticScore {
                    stem_clarity: 7.5,
                    distractor_plausibility: 7.0,
                    cognitive_rigor: 7.5,
                    syllabus_grounding: 7.5,
                    explanation_quality: 7.5,
                    weighted_average: 7.4,
                    actionable_flaws: vec!["Make stem explicitly mention vacuum condition".into()],
                }
            } else {
                CriticScore {
                    stem_clarity: 9.2,
                    distractor_plausibility: 9.0,
                    cognitive_rigor: 9.1,
                    syllabus_grounding: 9.3,
                    explanation_quality: 9.0,
                    weighted_average: 9.1,
                    actionable_flaws: vec![],
                }
            };
            serde_json::to_value(score)?
        } else {
            panic!("Unexpected mock prompt: system='{system}' user='{user}'");
        };

        Ok(LlmResponse {
            data: serde_json::from_value(value)?,
            usage: TokenUsage {
                prompt_tokens: 100,
                completion_tokens: 50,
                cost_usd: 0.001,
            },
            model: "mock-model".into(),
        })
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| {
                if t.contains("STMT_REFINED_READY") {
                    vec![0.0_f32, 1.0, 0.0]
                } else {
                    // Both NUM_ACCEPT and DUP_CANDIDATE share [1.0, 0.0, 0.0] -> second becomes RejectedDuplicate.
                    vec![1.0_f32, 0.0, 0.0]
                }
            })
            .collect())
    }
}

#[tokio::test]
async fn end_to_end_pipeline_exercises_all_gates_resumability_and_exports() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let tmp_dir = std::env::temp_dir().join(format!("qgen_e2e_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let bp_path = tmp_dir.join("test_bp.toml");
    std::fs::write(
        &bp_path,
        r#"
name = "e2e_test"
critic_threshold = 8.5

[type_weights]
numerical = 0.40
data_based = 0.00
assertion_reason = 0.20
statement_based = 0.20
conceptual_case = 0.20
match_following = 0.00

[bloom_weights]
apply = 0.40
analyze = 0.40
evaluate = 0.20

[difficulty_weights]
medium = 0.20
hard = 0.60
olympiad = 0.20
"#,
    )
    .unwrap();

    let db_path = tmp_dir.join("qgen_e2e.db");
    let out_dir = tmp_dir.join("out");
    let mut cfg = AppConfig::offline(db_path.clone());
    cfg.prompts_dir = root.join("configs/prompts");
    cfg.max_concurrency = 4;

    let db = Db::open(&db_path).await.unwrap();
    let llm = MockPipelineLlm::new();

    let tel = run_full_pipeline(
        &db,
        &llm,
        &cfg,
        &root.join("tests/fixtures/sample_chapter.md"),
        "thermo_01",
        &bp_path,
        5,
        &out_dir,
        false,
    )
    .await
    .unwrap();

    assert_eq!(tel.total_attempted, 5);
    assert_eq!(tel.accepted, 2);
    assert_eq!(tel.rejected_math, 1);
    assert_eq!(tel.rejected_blind_solve, 1);
    assert_eq!(tel.rejected_critic, 0);
    assert_eq!(tel.rejected_duplicate, 1);

    let all_questions = db.list_questions("thermo_01", false).await.unwrap();
    assert_eq!(all_questions.len(), 5);
    let refined = all_questions
        .iter()
        .find(|q| q.item.stem.contains("STMT_REFINED_READY"))
        .expect("refined statement item should be persisted");
    assert_eq!(refined.audit.refinement_attempts, 1);

    // Resumability check: re-running same blueprint & count makes zero additional LLM calls.
    let calls_before = llm.call_count();
    let tel_resumed = generate_and_verify(&db, &llm, &cfg, "thermo_01", &bp_path, 5, false)
        .await
        .unwrap();
    assert_eq!(llm.call_count(), calls_before);
    assert_eq!(tel_resumed.accepted, 2);

    // Export files verification
    let json_txt = std::fs::read_to_string(out_dir.join("questions.json")).unwrap();
    let qa_json_txt = std::fs::read_to_string(out_dir.join("qa_questions.json")).unwrap();
    let md_txt = std::fs::read_to_string(out_dir.join("exam.md")).unwrap();
    let csv_txt = std::fs::read_to_string(out_dir.join("anki.csv")).unwrap();
    let agririse_txt = std::fs::read_to_string(out_dir.join("agririse_questions.json")).unwrap();

    assert!(json_txt.contains("accepted_questions"));
    let qa_val: serde_json::Value = serde_json::from_str(&qa_json_txt).unwrap();
    assert_eq!(qa_val["questions"].as_array().unwrap().len(), 2);
    assert!(qa_val["questions"][0]["formatted"]
        .as_str()
        .unwrap()
        .starts_with("Q1."));
    assert!(md_txt.contains("Answer Key & Detailed Explanations"));
    assert!(md_txt.contains("Telemetry Summary"));
    assert!(csv_txt.starts_with("id,chapter_id,question_type,"));
    assert_eq!(csv_txt.matches(",thermo_01,").count(), 2);
    let agririse_val: serde_json::Value = serde_json::from_str(&agririse_txt).unwrap();
    assert_eq!(agririse_val.as_array().unwrap().len(), 2);
    assert!(agririse_val[0]["id"].as_str().unwrap().starts_with("qgen_"));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
