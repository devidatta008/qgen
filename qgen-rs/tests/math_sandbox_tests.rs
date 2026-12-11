use qgen_rs::schemas::blueprint::{BloomLevel, Difficulty};
use qgen_rs::schemas::question::{McqItem, OptionItem, QuestionPayload, QuestionType};
use qgen_rs::verification::math_sandbox::{
    parse_numeric_from_option, verify_item_math, verify_script_against_option,
};
use uuid::Uuid;

#[test]
fn accepts_valid_float_and_int_scripts_and_latex_options() {
    let res = verify_script_against_option(
        "let dH = -92200.0; let T = 298.0; let dS = -198.8; let dG = (dH - T * dS) / 1000.0; #{ answer: dG, distractors: [dG * 1.5, -dG, 0.0] }",
        "-32.96 kJ/mol",
    );
    assert!(res.passed, "expected pass, got {:?}", res.error);
    assert!((res.computed_value.unwrap() - (-32.9576)).abs() < 1e-3);

    // Integer outputs from Rhai should work seamlessly alongside FLOATs.
    let int_res =
        verify_script_against_option("#{ answer: 180, distractors: [420, -180, 120] }", "180 J");
    assert!(int_res.passed, "expected pass, got {:?}", int_res.error);

    // LaTeX scientific notation option matching.
    let sci_res = verify_script_against_option(
        "#{ answer: 1.5e-3, distractors: [3.0e-3, 1.5e-2, 4.5e-4] }",
        r"$1.5 \times 10^{-3}\text{ mol/L}$",
    );
    assert!(sci_res.passed, "expected pass, got {:?}", sci_res.error);
}

#[test]
fn parses_diverse_numeric_option_formats() {
    assert!((parse_numeric_from_option("1,250.5 J").unwrap() - 1250.5).abs() < 1e-9);
    assert!((parse_numeric_from_option("6.8e5 bar^-2").unwrap() - 6.8e5).abs() < 1e-3);
    assert!((parse_numeric_from_option(r"$10^{-5}$ M").unwrap() - 1e-5).abs() < 1e-12);
}

#[test]
fn rejects_infinite_loop_via_operation_limit() {
    let res = verify_script_against_option(
        "let x = 0.0; loop { x += 1.0; } #{ answer: x, distractors: [1.0, 2.0, 3.0] }",
        "10.0",
    );
    assert!(!res.passed);
    let err = res.error.unwrap();
    assert!(
        err.contains("operations") || err.contains("Rhai execution error"),
        "unexpected error: {err}"
    );
}

#[test]
fn rejects_array_memory_bomb_and_oversized_scripts() {
    let array_bomb = verify_script_against_option(
        "let a = [1, 2, 3, 4]; for i in 0..12 { a += a; } #{ answer: a.len(), distractors: [1.0, 2.0, 3.0] }",
        "10.0",
    );
    assert!(!array_bomb.passed);

    let huge = format!(
        "let x = 1.0;\n{}#{{\nanswer: x, distractors: [2.0, 3.0, 4.0]\n}}",
        "// pad\n".repeat(3000)
    );
    let huge_res = verify_script_against_option(&huge, "1.0");
    assert!(!huge_res.passed);
    assert!(huge_res
        .error
        .unwrap()
        .contains("exceeds maximum allowed size"));
}

#[test]
fn rejects_nan_and_infinity_results() {
    let nan_res = verify_script_against_option(
        "let x = 0.0 / 0.0; #{ answer: x, distractors: [1.0, 2.0, 3.0] }",
        "0.0",
    );
    assert!(!nan_res.passed);
    assert!(nan_res.error.unwrap().contains("NaN or infinite"));

    let inf_res = verify_script_against_option(
        "let x = 1.0 / 0.0; #{ answer: 10.0, distractors: [x, 2.0, 3.0] }",
        "10.0",
    );
    assert!(!inf_res.passed);
    assert!(inf_res.error.unwrap().contains("NaN or infinite"));
}

#[test]
fn rejects_duplicate_or_too_close_distractors_and_wrong_option_value() {
    let dup_res = verify_script_against_option(
        "#{ answer: 100.0, distractors: [100.5, 200.0, 300.0] }",
        "100.0 J",
    );
    assert!(!dup_res.passed);
    assert!(dup_res.error.unwrap().contains("Non-distinct"));

    let mismatch = verify_script_against_option(
        "#{ answer: 100.0, distractors: [50.0, 150.0, 200.0] }",
        "120.0 J",
    );
    assert!(!mismatch.passed);
    assert!(mismatch.error.unwrap().contains("tolerance"));
}

#[test]
fn disables_eval_and_skips_non_math_items() {
    let eval_res = verify_script_against_option(
        r#"eval("1+1"); #{ answer: 2.0, distractors: [1.0, 3.0, 4.0] }"#,
        "2.0",
    );
    assert!(!eval_res.passed);

    let conceptual = McqItem {
        id: Uuid::new_v4(),
        chapter_id: "ch1".into(),
        question_type: QuestionType::ConceptualCase,
        bloom_level: BloomLevel::Evaluate,
        difficulty: Difficulty::Hard,
        tested_concept_ids: vec!["C01".into()],
        stem: "Conceptual stem?".into(),
        payload: QuestionPayload::ConceptualCase { scenario: None },
        options: [
            OptionItem {
                label: 'A',
                text: "Opt A".into(),
                is_correct: true,
                distractor_misconception: None,
            },
            OptionItem {
                label: 'B',
                text: "Opt B".into(),
                is_correct: false,
                distractor_misconception: Some("M1".into()),
            },
            OptionItem {
                label: 'C',
                text: "Opt C".into(),
                is_correct: false,
                distractor_misconception: Some("M2".into()),
            },
            OptionItem {
                label: 'D',
                text: "Opt D".into(),
                is_correct: false,
                distractor_misconception: Some("M3".into()),
            },
        ],
        correct_label: 'A',
        detailed_explanation: "Explanation".into(),
    };
    assert!(verify_item_math(&conceptual).passed);
}
