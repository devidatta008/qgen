pub mod audit;
pub mod blueprint;
pub mod document;
pub mod knowledge;
pub mod question;

#[cfg(test)]
mod tests {
    use schemars::schema_for;
    use uuid::Uuid;

    use crate::schemas::audit::{AuditReport, AuditStatus, BlindSolveResult, CriticScore};
    use crate::schemas::blueprint::{BloomLevel, Difficulty, ExamBlueprint};
    use crate::schemas::document::{ChapterDoc, ExtractedTable, FormulaBlock, Section};
    use crate::schemas::knowledge::{
        CausalLink, ConceptNode, ConceptPack, FormulaSpec, VariableUnit,
    };
    use crate::schemas::question::{McqItem, OptionItem, QuestionPayload, QuestionType};

    #[test]
    fn json_schema_generation_succeeds_for_all_llm_structs() {
        let doc_schema = serde_json::to_value(schema_for!(ChapterDoc)).unwrap();
        assert!(doc_schema.get("properties").is_some());

        let pack_schema = serde_json::to_value(schema_for!(ConceptPack)).unwrap();
        assert!(pack_schema.get("properties").is_some());

        let bp_schema = serde_json::to_value(schema_for!(ExamBlueprint)).unwrap();
        assert!(bp_schema.get("properties").is_some());

        let mcq_schema = serde_json::to_value(schema_for!(McqItem)).unwrap();
        assert!(mcq_schema.get("properties").is_some());

        let blind_schema = serde_json::to_value(schema_for!(BlindSolveResult)).unwrap();
        assert!(blind_schema.get("properties").is_some());

        let critic_schema = serde_json::to_value(schema_for!(CriticScore)).unwrap();
        assert!(critic_schema.get("properties").is_some());

        let audit_schema = serde_json::to_value(schema_for!(AuditReport)).unwrap();
        assert!(audit_schema.get("properties").is_some());
    }

    #[test]
    fn concept_pack_and_mcq_validation_enforce_invariants() {
        let pack = ConceptPack {
            chapter_id: "ch1".into(),
            chapter_title: "Thermodynamics".into(),
            source_hash: "abc".into(),
            concepts: vec![ConceptNode {
                id: "C01".into(),
                title: "First Law".into(),
                section_ref: "S01".into(),
                core_explanation: "Energy is conserved".into(),
                edge_cases_and_exceptions: vec!["Open systems require enthalpy flow".into()],
                common_misconceptions: vec!["Sign convention confusion for work".into()],
                prerequisite_ids: vec![],
                related_ids: vec![],
            }],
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
                cause: "Isothermal ideal gas expansion".into(),
                effect: "Delta U equals zero".into(),
                mechanism: "U depends only on T for an ideal gas".into(),
                is_necessary_and_sufficient: false,
            }],
            data_tables: vec![ExtractedTable {
                id: "T01".into(),
                caption: "Heat capacities".into(),
                headers: vec!["Gas".into(), "Cv (J/mol K)".into()],
                rows: vec![vec!["He".into(), "12.47".into()]],
                units_note: Some("SI".into()),
            }],
        };
        pack.validate().unwrap();

        let item = McqItem {
            id: Uuid::new_v4(),
            chapter_id: "ch1".into(),
            question_type: QuestionType::Numerical,
            bloom_level: BloomLevel::Apply,
            difficulty: Difficulty::Medium,
            tested_concept_ids: vec!["C01".into()],
            stem:
                "A closed ideal gas absorbs 300 J and performs 120 J work on surroundings. Find ΔU."
                    .into(),
            payload: QuestionPayload::Numerical {
                given_data: vec!["q = +300 J".into(), "w = -120 J".into()],
                rhai_verification_script: "#{ answer: 180.0, distractors: [420.0, -180.0, 120.0] }"
                    .into(),
                expected_unit: "J".into(),
            },
            options: [
                OptionItem {
                    label: 'A',
                    text: "180 J".into(),
                    is_correct: true,
                    distractor_misconception: None,
                },
                OptionItem {
                    label: 'B',
                    text: "420 J".into(),
                    is_correct: false,
                    distractor_misconception: Some("Wrong sign on w".into()),
                },
                OptionItem {
                    label: 'C',
                    text: "-180 J".into(),
                    is_correct: false,
                    distractor_misconception: Some("Reversed sign convention".into()),
                },
                OptionItem {
                    label: 'D',
                    text: "120 J".into(),
                    is_correct: false,
                    distractor_misconception: Some("Conflated work with ΔU".into()),
                },
            ],
            correct_label: 'A',
            detailed_explanation: "ΔU = q + w = 300 - 120 = 180 J".into(),
        };
        item.validate_structure(Some(&pack.concept_ids())).unwrap();

        let _section = Section {
            id: "S01".into(),
            heading: "First Law".into(),
            level: 1,
            parent_headings: vec![],
            body: "Text".into(),
            table_ids: vec!["T01".into()],
            formula_ids: vec!["F01".into()],
        };
        let _fb = FormulaBlock {
            id: "F01".into(),
            latex: r"\Delta U = q + w".into(),
            context: "First Law".into(),
            is_display: true,
        };
        let _audit = AuditReport {
            math_check: None,
            blind_solve: None,
            critic_score: None,
            refinement_attempts: 0,
            final_status: AuditStatus::Accepted,
        };
    }
}
