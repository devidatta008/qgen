use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{QgenError, Result};
use crate::schemas::document::ExtractedTable;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ConceptPack {
    pub chapter_id: String,
    pub chapter_title: String,
    pub source_hash: String,
    pub concepts: Vec<ConceptNode>,
    pub formulas: Vec<FormulaSpec>,
    pub causal_links: Vec<CausalLink>,
    pub data_tables: Vec<ExtractedTable>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ConceptNode {
    pub id: String,
    pub title: String,
    pub section_ref: String,
    pub core_explanation: String,
    pub edge_cases_and_exceptions: Vec<String>,
    pub common_misconceptions: Vec<String>,
    pub prerequisite_ids: Vec<String>,
    pub related_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct FormulaSpec {
    pub id: String,
    pub latex: String,
    pub variables_with_units: Vec<VariableUnit>,
    pub validity_conditions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct VariableUnit {
    pub symbol: String,
    pub meaning: String,
    pub unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct CausalLink {
    pub cause: String,
    pub effect: String,
    pub mechanism: String,
    pub is_necessary_and_sufficient: bool,
}

impl ConceptPack {
    pub fn concept_ids(&self) -> HashSet<&str> {
        self.concepts.iter().map(|c| c.id.as_str()).collect()
    }

    /// Ensure concepts exist, IDs are unique, and cross-references resolve to known concept IDs.
    pub fn validate(&self) -> Result<()> {
        if self.concepts.is_empty() {
            return Err(QgenError::SchemaValidation(
                "ConceptPack must contain at least one ConceptNode".to_string(),
            ));
        }

        let mut seen = HashSet::with_capacity(self.concepts.len());
        for node in &self.concepts {
            if node.id.trim().is_empty() {
                return Err(QgenError::SchemaValidation(
                    "ConceptNode id must not be empty".to_string(),
                ));
            }
            if !seen.insert(node.id.as_str()) {
                return Err(QgenError::SchemaValidation(format!(
                    "Duplicate ConceptNode id '{}'",
                    node.id
                )));
            }
        }

        for node in &self.concepts {
            for dep in node.prerequisite_ids.iter().chain(&node.related_ids) {
                if !seen.contains(dep.as_str()) {
                    return Err(QgenError::SchemaValidation(format!(
                        "ConceptNode '{}' references unknown concept id '{dep}'",
                        node.id
                    )));
                }
            }
        }

        Ok(())
    }

    /// Drop dangling prerequisite/related edges after cross-subtopic merging.
    pub fn prune_dangling_links(&mut self) {
        let valid: HashSet<String> = self.concepts.iter().map(|c| c.id.clone()).collect();
        for node in &mut self.concepts {
            let self_id = node.id.clone();
            node.prerequisite_ids
                .retain(|id| id != &self_id && valid.contains(id));
            node.related_ids
                .retain(|id| id != &self_id && valid.contains(id));
        }
    }
}
