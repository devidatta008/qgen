use qgen_rs::schemas::audit::{AuditReport, AuditStatus};
use qgen_rs::schemas::blueprint::{BloomLevel, Difficulty};
use qgen_rs::schemas::question::{McqItem, OptionItem, QuestionPayload, QuestionType};
use qgen_rs::storage::Db;
use qgen_rs::verification::dedup::{
    check_against_accepted, check_lexical_against_accepted, cosine_similarity, lexical_similarity,
    DEFAULT_DEDUP_THRESHOLD, DEFAULT_LEXICAL_DEDUP_THRESHOLD,
};
use uuid::Uuid;

fn dummy_item(chapter_id: &str) -> McqItem {
    McqItem {
        id: Uuid::new_v4(),
        chapter_id: chapter_id.into(),
        question_type: QuestionType::ConceptualCase,
        bloom_level: BloomLevel::Analyze,
        difficulty: Difficulty::Hard,
        tested_concept_ids: vec!["C01".into()],
        stem: "Why is internal energy constant for an isothermal ideal gas?".into(),
        payload: QuestionPayload::ConceptualCase { scenario: None },
        options: [
            OptionItem {
                label: 'A',
                text: "U depends only on T".into(),
                is_correct: true,
                distractor_misconception: None,
            },
            OptionItem {
                label: 'B',
                text: "q equals zero".into(),
                is_correct: false,
                distractor_misconception: Some("Adiabatic vs isothermal".into()),
            },
            OptionItem {
                label: 'C',
                text: "w equals zero".into(),
                is_correct: false,
                distractor_misconception: Some("Isochoric vs isothermal".into()),
            },
            OptionItem {
                label: 'D',
                text: "PV equals zero".into(),
                is_correct: false,
                distractor_misconception: Some("Invalid gas law".into()),
            },
        ],
        correct_label: 'A',
        detailed_explanation: "Ideal gas molecules have no intermolecular potential energy.".into(),
    }
}

#[test]
fn cosine_similarity_handles_identical_orthogonal_and_zero_vectors() {
    assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-9);
    assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-9);
    assert!(cosine_similarity(&[0.0, 0.0], &[1.0, 2.0]).abs() < 1e-9);
    assert!(cosine_similarity(&[1.0], &[1.0, 2.0]).abs() < 1e-9);
}

#[tokio::test]
async fn sqlite_dedup_accepts_below_threshold_and_rejects_at_or_above_085() {
    let db = Db::open_in_memory().await.unwrap();
    let item1 = dummy_item("thermo_01");
    let audit = AuditReport {
        math_check: None,
        blind_solve: None,
        critic_score: None,
        refinement_attempts: 0,
        final_status: AuditStatus::Accepted,
    };

    // Baseline accepted embedding along unit axis e_0
    let emb1 = vec![1.0_f32, 0.0, 0.0];
    db.save_question_and_audit(&item1, &audit, Some(&emb1), None)
        .await
        .unwrap();

    // Cosine = 0.80 < 0.85 -> distinct
    let distinct_vec = vec![0.80_f32, 0.60, 0.0];
    let (is_dup, sim) =
        check_against_accepted(&db, "thermo_01", &distinct_vec, DEFAULT_DEDUP_THRESHOLD)
            .await
            .unwrap();
    assert!(!is_dup);
    assert!((sim - 0.80).abs() < 1e-5);

    // Cosine = 0.90 >= 0.85 -> duplicate
    let near_dup_vec = vec![0.90_f32, 0.4358899, 0.0];
    let (is_dup2, sim2) =
        check_against_accepted(&db, "thermo_01", &near_dup_vec, DEFAULT_DEDUP_THRESHOLD)
            .await
            .unwrap();
    assert!(is_dup2);
    assert!(sim2 >= 0.85);

    // Different chapter should NOT collide
    let (other_ch_dup, _) =
        check_against_accepted(&db, "other_ch", &near_dup_vec, DEFAULT_DEDUP_THRESHOLD)
            .await
            .unwrap();
    assert!(!other_ch_dup);

    // Lexical fallback dedup rejects near-identical re-submission when embeddings are absent
    let same_q = dummy_item("thermo_01");
    let (lex_dup, lex_sim) =
        check_lexical_against_accepted(&db, "thermo_01", &same_q, DEFAULT_LEXICAL_DEDUP_THRESHOLD)
            .await
            .unwrap();
    assert!(lex_dup);
    assert!(lex_sim >= 0.99);

    // Lexical fallback dedup rejects near-identical re-submission when embeddings are absent
    let same_q = dummy_item("thermo_01");
    let (lex_dup, lex_sim) =
        check_lexical_against_accepted(&db, "thermo_01", &same_q, DEFAULT_LEXICAL_DEDUP_THRESHOLD)
            .await
            .unwrap();
    assert!(lex_dup);
    assert!(lex_sim >= 0.99);

    // Distinct AssertionReason payloads with identical A-D options must not collide
    let ar1 = McqItem {
        question_type: QuestionType::AssertionReason,
        stem: "Evaluate Assertion and Reason:".into(),
        payload: QuestionPayload::AssertionReason {
            assertion: "Bacterial rho helicase binds single-stranded rut sites in RNA.".into(),
            reason: "Rho tracks downstream to unwind RNA-DNA hybrids after hairpin pause.".into(),
        },
        options: [
            OptionItem {
                label: 'A',
                text: "Both Assertion and Reason true, R explains A".into(),
                is_correct: true,
                distractor_misconception: None,
            },
            OptionItem {
                label: 'B',
                text: "Both Assertion and Reason true, R does not explain A".into(),
                is_correct: false,
                distractor_misconception: Some("M1".into()),
            },
            OptionItem {
                label: 'C',
                text: "Assertion true, Reason false".into(),
                is_correct: false,
                distractor_misconception: Some("M2".into()),
            },
            OptionItem {
                label: 'D',
                text: "Assertion false, Reason true".into(),
                is_correct: false,
                distractor_misconception: Some("M3".into()),
            },
        ],
        ..dummy_item("thermo_01")
    };
    let ar2 = McqItem {
        payload: QuestionPayload::AssertionReason {
            assertion: "Group I Tetrahymena introns self-splice using exogenous guanosine.".into(),
            reason: "Two phosphoester transfers conserve total phosphodiester bond energy.".into(),
        },
        ..ar1.clone()
    };
    assert!(lexical_similarity(&ar1, &ar2) < DEFAULT_LEXICAL_DEDUP_THRESHOLD);
}
