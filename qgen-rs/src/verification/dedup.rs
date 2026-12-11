use std::collections::HashSet;

use crate::error::{QgenError, Result};
use crate::llm::LlmProvider;
use crate::schemas::question::McqItem;
use crate::storage::Db;

pub const DEFAULT_DEDUP_THRESHOLD: f64 = 0.85;
pub const DEFAULT_LEXICAL_DEDUP_THRESHOLD: f64 = 0.72;

pub fn item_embedding_text(item: &McqItem) -> String {
    let payload = crate::export::format_payload_block(item);
    let opts = item
        .options
        .iter()
        .map(|o| format!("{}: {}", o.label, o.text))
        .collect::<Vec<_>>()
        .join(" | ");
    if payload.trim().is_empty() {
        format!("{} {}", item.stem, opts)
    } else {
        format!("{} {} {}", item.stem, payload.trim(), opts)
    }
}

fn token_set(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| w.len() >= 2)
        .collect()
}

pub fn lexical_similarity(a: &McqItem, b: &McqItem) -> f64 {
    let sa = token_set(&item_embedding_text(a));
    let sb = token_set(&item_embedding_text(b));
    let full = jaccard(&sa, &sb);
    let stem_a_raw = format!("{} {}", a.stem, crate::export::format_payload_block(a));
    let stem_b_raw = format!("{} {}", b.stem, crate::export::format_payload_block(b));
    let stem_a = token_set(&stem_a_raw);
    let stem_b = token_set(&stem_b_raw);
    full.max(jaccard(&stem_a, &stem_b))
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = (a.len() + b.len()) as f64 - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// Offline lexical fallback dedup against Accepted questions in SQLite when `MODEL_EMBED` is unset.
pub async fn check_lexical_against_accepted(
    db: &Db,
    chapter_id: &str,
    candidate: &McqItem,
    threshold: f64,
) -> Result<(bool, f64)> {
    let existing = db.list_questions(chapter_id, true).await?;
    let mut max_sim = 0.0_f64;
    for stored in &existing {
        let sim = lexical_similarity(candidate, &stored.item);
        if sim > max_sim {
            max_sim = sim;
        }
    }
    Ok((max_sim >= threshold, max_sim))
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = x as f64;
        let yf = y as f64;
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0)
    }
}

pub async fn compute_item_embedding<L: LlmProvider + ?Sized>(
    llm: &L,
    item: &McqItem,
) -> Result<Vec<f32>> {
    let input = vec![item_embedding_text(item)];
    let mut vecs = llm.embed(&input).await?;
    vecs.pop().ok_or_else(|| QgenError::LlmApi {
        status: 502,
        message: "Embedding provider returned 0 vectors".to_string(),
    })
}

/// Compare candidate vector against all Accepted embeddings in SQLite for `chapter_id`.
pub async fn check_against_accepted(
    db: &Db,
    chapter_id: &str,
    candidate: &[f32],
    threshold: f64,
) -> Result<(bool, f64)> {
    let existing = db.list_accepted_embeddings(chapter_id).await?;
    let mut max_sim = 0.0_f64;
    for stored in existing {
        let sim = cosine_similarity(candidate, &stored.vector);
        if sim > max_sim {
            max_sim = sim;
        }
    }
    Ok((max_sim >= threshold, max_sim))
}
