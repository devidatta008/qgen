use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ChapterDoc {
    pub chapter_id: String,
    pub title: String,
    pub source_path: String,
    pub source_hash: String,
    pub sections: Vec<Section>,
    pub tables: Vec<ExtractedTable>,
    pub formulas: Vec<FormulaBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    pub heading: String,
    pub level: u8,
    pub parent_headings: Vec<String>,
    pub body: String,
    pub table_ids: Vec<String>,
    pub formula_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ExtractedTable {
    pub id: String,
    pub caption: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub units_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct FormulaBlock {
    pub id: String,
    pub latex: String,
    pub context: String,
    pub is_display: bool,
}
