use std::collections::{HashMap, HashSet};
use std::path::Path;

use futures::stream::{self, StreamExt};
use minijinja::{context, Environment};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::error::Result;
use crate::generators::read_prompt_or_builtin;
use crate::ingestion::splitter::{split_chapter_into_windows, SectionWindow};
use crate::llm::{LlmProvider, ModelTier};
use crate::schemas::document::ChapterDoc;
use crate::schemas::knowledge::{CausalLink, ConceptNode, ConceptPack, FormulaSpec};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WindowExtraction {
    pub concepts: Vec<ConceptNode>,
    pub formulas: Vec<FormulaSpec>,
    pub causal_links: Vec<CausalLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ConceptLinkPatch {
    pub concept_id: String,
    pub prerequisite_ids: Vec<String>,
    pub related_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CrossLinkOutput {
    pub links: Vec<ConceptLinkPatch>,
    pub causal_links: Vec<CausalLink>,
}

/// Multi-pass concept extractor: Pass 1 extracts per-window concepts/formulas/causal links;
/// Pass 2 normalizes IDs, deduplicates across windows, and synthesizes cross-subtopic graph edges.
pub async fn extract_concept_pack<L: LlmProvider + ?Sized>(
    doc: &ChapterDoc,
    llm: &L,
    prompts_dir: &Path,
    max_concurrency: usize,
) -> Result<ConceptPack> {
    let template_src = read_prompt_or_builtin(prompts_dir, "concept_extract.j2")?;
    let mut env = Environment::new();
    env.add_template("concept_extract", &template_src)?;
    let tmpl = env.get_template("concept_extract")?;

    let windows = split_chapter_into_windows(doc, 3000);
    info!(
        chapter_id = %doc.chapter_id,
        windows = windows.len(),
        "Running Pass 1 concept extraction across section windows"
    );

    let rendered_prompts: Vec<(usize, String)> = windows
        .iter()
        .map(|w| render_extract_prompt(&tmpl, doc, w))
        .collect::<Result<Vec<_>>>()?;

    let concurrency = max_concurrency.max(1);
    let mut pass1_results: Vec<(usize, WindowExtraction)> = stream::iter(rendered_prompts)
        .map(|(idx, prompt)| async move {
            let resp = llm
                .generate_structured::<WindowExtraction>(
                    ModelTier::Fast,
                    "You output strictly valid JSON conforming to the provided schema.",
                    &prompt,
                    0.1,
                )
                .await?;
            Ok::<_, crate::error::QgenError>((idx, resp.data))
        })
        .buffer_unordered(concurrency)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<Vec<_>>>()?;

    pass1_results.sort_by_key(|(idx, _)| *idx);

    let mut pack = merge_window_extractions(doc, pass1_results);

    // Pass 2: Cross-subtopic graph synthesis whenever multiple windows or multiple concepts exist.
    if windows.len() > 1 || pack.concepts.len() >= 2 {
        let merge_prompt = tmpl.render(context!(
            mode => "merge_links",
            chapter_id => &doc.chapter_id,
            chapter_title => &doc.title,
            concepts => &pack.concepts,
        ))?;
        let resp = llm
            .generate_structured::<CrossLinkOutput>(
                ModelTier::Fast,
                "You output strictly valid JSON conforming to the provided schema.",
                &merge_prompt,
                0.1,
            )
            .await?;
        apply_cross_links(&mut pack, resp.data);
    }

    pack.prune_dangling_links();
    pack.validate()?;
    Ok(pack)
}

fn render_extract_prompt(
    tmpl: &minijinja::Template<'_, '_>,
    doc: &ChapterDoc,
    w: &SectionWindow,
) -> Result<(usize, String)> {
    let prompt = tmpl.render(context!(
        mode => "extract",
        chapter_id => &doc.chapter_id,
        chapter_title => &doc.title,
        section_ids => &w.section_ids,
        window_text => &w.text,
        tables => &w.tables,
        formulas => &w.formulas,
    ))?;
    Ok((w.window_index, prompt))
}

fn merge_window_extractions(
    doc: &ChapterDoc,
    window_outputs: Vec<(usize, WindowExtraction)>,
) -> ConceptPack {
    let mut concepts: Vec<ConceptNode> = Vec::new();
    let mut title_to_id: HashMap<String, String> = HashMap::new();
    let mut local_id_remaps: Vec<(usize, HashMap<String, String>)> = Vec::new();

    for (win_idx, ext) in &window_outputs {
        let mut win_map = HashMap::new();
        for node in &ext.concepts {
            let norm_title = normalize_key(&node.title);
            if let Some(existing_id) = title_to_id.get(&norm_title) {
                win_map.insert(node.id.clone(), existing_id.clone());
                if let Some(existing) = concepts.iter_mut().find(|c| &c.id == existing_id) {
                    merge_unique(
                        &mut existing.edge_cases_and_exceptions,
                        &node.edge_cases_and_exceptions,
                    );
                    merge_unique(
                        &mut existing.common_misconceptions,
                        &node.common_misconceptions,
                    );
                }
            } else {
                let new_id = format!("C{:02}", concepts.len() + 1);
                win_map.insert(node.id.clone(), new_id.clone());
                title_to_id.insert(norm_title, new_id.clone());
                let mut cloned = node.clone();
                cloned.id = new_id;
                concepts.push(cloned);
            }
        }
        local_id_remaps.push((*win_idx, win_map));
    }

    // Remap window-local prerequisite/related IDs into global C01.. IDs.
    for (win_idx, ext) in &window_outputs {
        let Some((_, map)) = local_id_remaps.iter().find(|(i, _)| i == win_idx) else {
            continue;
        };
        for node in &ext.concepts {
            let Some(global_id) = map.get(&node.id) else {
                continue;
            };
            if let Some(target) = concepts.iter_mut().find(|c| &c.id == global_id) {
                let mapped_pre: Vec<String> = node
                    .prerequisite_ids
                    .iter()
                    .filter_map(|id| map.get(id).cloned())
                    .collect();
                let mapped_rel: Vec<String> = node
                    .related_ids
                    .iter()
                    .filter_map(|id| map.get(id).cloned())
                    .collect();
                merge_unique(&mut target.prerequisite_ids, &mapped_pre);
                merge_unique(&mut target.related_ids, &mapped_rel);
            }
        }
    }

    let mut formulas: Vec<FormulaSpec> = Vec::new();
    let mut seen_latex: HashSet<String> = HashSet::new();
    for (_, ext) in &window_outputs {
        for f in &ext.formulas {
            let key = normalize_key(&f.latex);
            if !key.is_empty() && seen_latex.insert(key) {
                let mut cloned = f.clone();
                cloned.id = format!("F{:02}", formulas.len() + 1);
                formulas.push(cloned);
            }
        }
    }

    let mut causal_links: Vec<CausalLink> = Vec::new();
    let mut seen_causal: HashSet<(String, String)> = HashSet::new();
    for (_, ext) in window_outputs {
        for link in ext.causal_links {
            let key = (normalize_key(&link.cause), normalize_key(&link.effect));
            if seen_causal.insert(key) {
                causal_links.push(link);
            }
        }
    }

    ConceptPack {
        chapter_id: doc.chapter_id.clone(),
        chapter_title: doc.title.clone(),
        source_hash: doc.source_hash.clone(),
        concepts,
        formulas,
        causal_links,
        data_tables: doc.tables.clone(),
    }
}

fn apply_cross_links(pack: &mut ConceptPack, patch: CrossLinkOutput) {
    for link in patch.links {
        if let Some(node) = pack.concepts.iter_mut().find(|c| c.id == link.concept_id) {
            merge_unique(&mut node.prerequisite_ids, &link.prerequisite_ids);
            merge_unique(&mut node.related_ids, &link.related_ids);
        }
    }
    let mut seen_causal: HashSet<(String, String)> = pack
        .causal_links
        .iter()
        .map(|l| (normalize_key(&l.cause), normalize_key(&l.effect)))
        .collect();
    for cl in patch.causal_links {
        let key = (normalize_key(&cl.cause), normalize_key(&cl.effect));
        if seen_causal.insert(key) {
            pack.causal_links.push(cl);
        }
    }
}

fn normalize_key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn merge_unique(dst: &mut Vec<String>, src: &[String]) {
    for item in src {
        if !dst.contains(item) {
            dst.push(item.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use async_trait::async_trait;
    use schemars::JsonSchema;
    use serde::de::DeserializeOwned;

    use super::*;
    use crate::ingestion::extract_chapter;
    use crate::llm::{LlmResponse, TokenUsage};
    use crate::schemas::knowledge::{CausalLink, ConceptNode, FormulaSpec, VariableUnit};

    struct MockKnowledgeLlm;

    #[async_trait]
    impl LlmProvider for MockKnowledgeLlm {
        async fn generate_structured<T: DeserializeOwned + JsonSchema>(
            &self,
            _tier: ModelTier,
            _system: &str,
            user: &str,
            _temperature: f32,
        ) -> Result<LlmResponse<T>> {
            let json = if user.contains("ConceptNodes below") {
                serde_json::to_value(CrossLinkOutput {
                    links: vec![ConceptLinkPatch {
                        concept_id: "C02".into(),
                        prerequisite_ids: vec!["C01".into()],
                        related_ids: vec![],
                    }],
                    causal_links: vec![CausalLink {
                        cause: "Exothermic reaction heated".into(),
                        effect: "Equilibrium constant K decreases".into(),
                        mechanism: "van 't Hoff relation shifts equilibrium toward reactants"
                            .into(),
                        is_necessary_and_sufficient: false,
                    }],
                })?
            } else {
                let concept_title = if user.contains("First Law") {
                    "First Law of Thermodynamics"
                } else {
                    "Gibbs Free Energy and Equilibrium"
                };
                serde_json::to_value(WindowExtraction {
                    concepts: vec![ConceptNode {
                        id: "C01".into(),
                        title: concept_title.into(),
                        section_ref: "S02".into(),
                        core_explanation: "Thermodynamic state relation".into(),
                        edge_cases_and_exceptions: vec!["Ideal gas isothermal expansion".into()],
                        common_misconceptions: vec!["Sign error on work".into()],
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
                    causal_links: vec![],
                })?
            };
            Ok(LlmResponse {
                data: serde_json::from_value(json)?,
                usage: TokenUsage::default(),
                model: "mock-fast".into(),
            })
        }

        async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>> {
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn multi_pass_extraction_merges_and_validates_on_sample_chapter() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let doc = extract_chapter(
            &root.join("tests/fixtures/sample_chapter.md"),
            "thermo_01",
            None,
        )
        .await
        .unwrap();
        let pack = extract_concept_pack(&doc, &MockKnowledgeLlm, &root.join("configs/prompts"), 2)
            .await
            .unwrap();

        pack.validate().unwrap();
        assert!(!pack.concepts.is_empty());
        assert_eq!(pack.data_tables.len(), 2);
        assert!(
            pack.concepts.iter().any(|c| !c.prerequisite_ids.is_empty())
                || pack.concepts.len() == 1
        );
    }
}
