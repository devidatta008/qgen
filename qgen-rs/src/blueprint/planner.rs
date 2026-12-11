use crate::blueprint::validate_blueprint;
use crate::error::{QgenError, Result};
use crate::schemas::blueprint::{BloomLevel, Difficulty, ExamBlueprint, QuestionSlot};
use crate::schemas::knowledge::ConceptPack;
use crate::schemas::question::QuestionType;

/// Allocate exact `QuestionSlot`s from `ConceptPack` density and `ExamBlueprint` ratios.
pub fn plan_slots(
    pack: &ConceptPack,
    bp: &ExamBlueprint,
    count: usize,
) -> Result<Vec<QuestionSlot>> {
    if count == 0 {
        return Err(QgenError::Blueprint(
            "Question count must be greater than 0".to_string(),
        ));
    }
    pack.validate()?;
    validate_blueprint(bp)?;

    // Adjust archetype weights cleanly when the chapter has no tables or no formulas.
    let mut w_num = bp.type_weights.numerical.max(0.0);
    let mut w_data = bp.type_weights.data_based.max(0.0);
    let w_ar = bp.type_weights.assertion_reason.max(0.0);
    let mut w_stmt = bp.type_weights.statement_based.max(0.0);
    let mut w_conc = bp.type_weights.conceptual_case.max(0.0);
    let mut w_match = bp.type_weights.match_following.max(0.0);

    if pack.data_tables.is_empty() && w_data > 0.0 {
        if !pack.formulas.is_empty() {
            w_num += w_data * 0.5;
            w_conc += w_data * 0.5;
        } else {
            w_conc += w_data;
        }
        w_data = 0.0;
    }
    if pack.formulas.is_empty() && pack.data_tables.is_empty() && w_num > 0.0 {
        w_conc += w_num * 0.5;
        w_stmt += w_num * 0.5;
        w_num = 0.0;
    }
    if pack.concepts.len() < 3 && w_match > 0.0 {
        w_conc += w_match;
        w_match = 0.0;
    }

    let type_alloc = allocate_weighted(
        count,
        &[
            (QuestionType::Numerical, w_num),
            (QuestionType::DataBased, w_data),
            (QuestionType::AssertionReason, w_ar),
            (QuestionType::StatementBased, w_stmt),
            (QuestionType::ConceptualCase, w_conc),
            (QuestionType::MatchFollowing, w_match),
        ],
    )?;

    let bloom_alloc = allocate_weighted(
        count,
        &[
            (BloomLevel::Apply, bp.bloom_weights.apply.max(0.0)),
            (BloomLevel::Analyze, bp.bloom_weights.analyze.max(0.0)),
            (BloomLevel::Evaluate, bp.bloom_weights.evaluate.max(0.0)),
        ],
    )?;

    let diff_alloc = allocate_weighted(
        count,
        &[
            (Difficulty::Medium, bp.difficulty_weights.medium.max(0.0)),
            (Difficulty::Hard, bp.difficulty_weights.hard.max(0.0)),
            (
                Difficulty::Olympiad,
                bp.difficulty_weights.olympiad.max(0.0),
            ),
        ],
    )?;

    let types = interleave_buckets(type_alloc);
    let blooms = interleave_buckets(bloom_alloc);
    let diffs = interleave_buckets(diff_alloc);

    let concept_count = pack.concepts.len();
    let formula_count = pack.formulas.len();
    let table_count = pack.data_tables.len();
    let causal_count = pack.causal_links.len();

    let mut type_cursors: std::collections::HashMap<QuestionType, usize> =
        std::collections::HashMap::new();
    let mut slots = Vec::with_capacity(count);
    for idx in 0..count {
        let qtype = types[idx];
        let bloom = blooms[idx];
        let diff = diffs[idx];
        let type_occ = {
            let entry = type_cursors.entry(qtype).or_insert(0);
            let cur = *entry;
            *entry += 1;
            cur
        };

        let type_offset = match qtype {
            QuestionType::Numerical => 0,
            QuestionType::ConceptualCase => concept_count / 6,
            QuestionType::StatementBased => (2 * concept_count) / 6,
            QuestionType::DataBased => (3 * concept_count) / 6,
            QuestionType::AssertionReason => (4 * concept_count) / 6,
            QuestionType::MatchFollowing => (5 * concept_count) / 6,
        };
        let target_concept_ids =
            pick_concepts_for_slot(pack, qtype, type_occ + type_offset, concept_count);
        let target_formula_ids = if formula_count > 0
            && matches!(
                qtype,
                QuestionType::Numerical | QuestionType::ConceptualCase | QuestionType::DataBased
            ) {
            vec![pack.formulas[idx % formula_count].id.clone()]
        } else {
            Vec::new()
        };
        let target_table_ids = if table_count > 0 && qtype == QuestionType::DataBased {
            vec![pack.data_tables[idx % table_count].id.clone()]
        } else {
            Vec::new()
        };

        let focus_hint = match qtype {
            QuestionType::AssertionReason if causal_count > 0 => {
                let link = &pack.causal_links[idx % causal_count];
                Some(format!(
                    "Causal mechanism: {} -> {}",
                    link.cause, link.effect
                ))
            }
            QuestionType::StatementBased => pack
                .concepts
                .iter()
                .find(|c| {
                    target_concept_ids.contains(&c.id) && !c.edge_cases_and_exceptions.is_empty()
                })
                .and_then(|c| {
                    let i = type_occ % c.edge_cases_and_exceptions.len();
                    c.edge_cases_and_exceptions.get(i).cloned()
                }),
            _ => None,
        };

        slots.push(QuestionSlot {
            slot_index: idx,
            question_type: qtype,
            bloom_level: bloom,
            difficulty: diff,
            target_concept_ids,
            target_formula_ids,
            target_table_ids,
            focus_hint,
        });
    }

    Ok(slots)
}

fn pick_concepts_for_slot(
    pack: &ConceptPack,
    qtype: QuestionType,
    idx: usize,
    concept_count: usize,
) -> Vec<String> {
    match qtype {
        QuestionType::MatchFollowing => {
            let take_n = concept_count.min(4);
            (0..take_n)
                .map(|offset| pack.concepts[(idx + offset) % concept_count].id.clone())
                .collect()
        }
        QuestionType::StatementBased | QuestionType::ConceptualCase if concept_count >= 2 => {
            let primary = &pack.concepts[idx % concept_count];
            let secondary = primary
                .related_ids
                .first()
                .or_else(|| primary.prerequisite_ids.first())
                .cloned()
                .unwrap_or_else(|| pack.concepts[(idx + 1) % concept_count].id.clone());
            if secondary == primary.id {
                vec![primary.id.clone()]
            } else {
                vec![primary.id.clone(), secondary]
            }
        }
        _ => vec![pack.concepts[idx % concept_count].id.clone()],
    }
}

/// Hamilton (largest remainder) integer apportionment summing strictly to `total`.
fn allocate_weighted<T: Copy>(total: usize, weights: &[(T, f32)]) -> Result<Vec<(T, usize)>> {
    let sum: f32 = weights.iter().map(|(_, w)| *w).sum();
    if sum <= 0.0 {
        return Err(QgenError::Blueprint(
            "Weighted allocation failed: all weights are 0".to_string(),
        ));
    }

    let mut counts: Vec<(T, usize, f32)> = weights
        .iter()
        .map(|&(item, w)| {
            let exact = (w as f64 / sum as f64) * total as f64;
            let floor = exact.floor() as usize;
            let rem = (exact - floor as f64) as f32;
            (item, floor, rem)
        })
        .collect();

    let assigned: usize = counts.iter().map(|(_, c, _)| *c).sum();
    let mut remaining = total.saturating_sub(assigned);

    // Deterministic tie-breaking by descending remainder then original order.
    let mut order: Vec<usize> = (0..counts.len()).collect();
    order.sort_by(|&a, &b| {
        counts[b]
            .2
            .partial_cmp(&counts[a].2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.cmp(&b))
    });

    for &i in order.iter().cycle() {
        if remaining == 0 {
            break;
        }
        if weights[i].1 > 0.0 {
            counts[i].1 += 1;
            remaining -= 1;
        }
    }

    Ok(counts.into_iter().map(|(item, c, _)| (item, c)).collect())
}

/// Spread items across the output vector evenly instead of grouping identical types consecutively.
fn interleave_buckets<T: Copy>(buckets: Vec<(T, usize)>) -> Vec<T> {
    let total: usize = buckets.iter().map(|(_, c)| *c).sum();
    let mut rem: Vec<(T, usize)> = buckets.into_iter().filter(|(_, c)| *c > 0).collect();
    let mut out = Vec::with_capacity(total);
    let mut cursor = 0usize;

    while out.len() < total && !rem.is_empty() {
        let idx = cursor % rem.len();
        out.push(rem[idx].0);
        rem[idx].1 -= 1;
        if rem[idx].1 == 0 {
            rem.remove(idx);
            if !rem.is_empty() {
                cursor = idx % rem.len();
            }
        } else {
            cursor += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::blueprint::load_blueprint;
    use crate::schemas::document::ExtractedTable;
    use crate::schemas::knowledge::{CausalLink, ConceptNode, FormulaSpec};

    fn sample_pack(with_tables: bool, with_formulas: bool) -> ConceptPack {
        ConceptPack {
            chapter_id: "ch1".into(),
            chapter_title: "Thermo".into(),
            source_hash: "h".into(),
            concepts: vec![
                ConceptNode {
                    id: "C01".into(),
                    title: "First Law".into(),
                    section_ref: "S01".into(),
                    core_explanation: "Conservation of energy".into(),
                    edge_cases_and_exceptions: vec!["Free expansion".into()],
                    common_misconceptions: vec!["Sign error".into()],
                    prerequisite_ids: vec![],
                    related_ids: vec!["C02".into()],
                },
                ConceptNode {
                    id: "C02".into(),
                    title: "Gibbs Energy".into(),
                    section_ref: "S02".into(),
                    core_explanation: "Spontaneity".into(),
                    edge_cases_and_exceptions: vec!["Kinetic barrier".into()],
                    common_misconceptions: vec!["Confusing kinetics with thermo".into()],
                    prerequisite_ids: vec!["C01".into()],
                    related_ids: vec![],
                },
                ConceptNode {
                    id: "C03".into(),
                    title: "van 't Hoff".into(),
                    section_ref: "S03".into(),
                    core_explanation: "K vs T".into(),
                    edge_cases_and_exceptions: vec!["Inert gas at constant V".into()],
                    common_misconceptions: vec!["Shifting K with inert gas".into()],
                    prerequisite_ids: vec!["C02".into()],
                    related_ids: vec![],
                },
            ],
            formulas: if with_formulas {
                vec![FormulaSpec {
                    id: "F01".into(),
                    latex: r"\Delta G = \Delta H - T\Delta S".into(),
                    variables_with_units: vec![],
                    validity_conditions: vec![],
                }]
            } else {
                vec![]
            },
            causal_links: vec![CausalLink {
                cause: "Exothermic T increase".into(),
                effect: "K decreases".into(),
                mechanism: "van 't Hoff".into(),
                is_necessary_and_sufficient: false,
            }],
            data_tables: if with_tables {
                vec![ExtractedTable {
                    id: "T01".into(),
                    caption: "Table 1".into(),
                    headers: vec!["T (K)".into(), "Kp".into()],
                    rows: vec![vec!["300".into(), "6.8e5".into()]],
                    units_note: None,
                }]
            } else {
                vec![]
            },
        }
    }

    #[test]
    fn planner_loads_both_blueprints_and_allocates_exact_slots() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let bp_default =
            load_blueprint(&root.join("configs/blueprints/default_exam.toml")).unwrap();
        let bp_stem = load_blueprint(&root.join("configs/blueprints/stem_rigorous.toml")).unwrap();
        let pack = sample_pack(true, true);

        let slots = plan_slots(&pack, &bp_default, 20).unwrap();
        assert_eq!(slots.len(), 20);
        assert!(slots.iter().all(|s| !s.target_concept_ids.is_empty()));

        let stem_slots = plan_slots(&pack, &bp_stem, 10).unwrap();
        assert_eq!(stem_slots.len(), 10);
        let num_cnt = stem_slots
            .iter()
            .filter(|s| s.question_type == QuestionType::Numerical)
            .count();
        assert!(num_cnt >= 3);
    }

    #[test]
    fn planner_redistributes_data_slots_when_pack_has_no_tables() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let bp = load_blueprint(&root.join("configs/blueprints/default_exam.toml")).unwrap();
        let pack = sample_pack(false, true);

        let slots = plan_slots(&pack, &bp, 12).unwrap();
        assert_eq!(slots.len(), 12);
        assert!(slots
            .iter()
            .all(|s| s.question_type != QuestionType::DataBased));
    }
}
