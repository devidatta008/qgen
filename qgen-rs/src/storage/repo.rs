use std::collections::HashMap;

use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use uuid::Uuid;

use crate::error::{QgenError, Result};
use crate::schemas::audit::{AuditReport, AuditStatus, TelemetrySummary};
use crate::schemas::blueprint::QuestionSlot;
use crate::schemas::document::ChapterDoc;
use crate::schemas::knowledge::ConceptPack;
use crate::schemas::question::McqItem;
use crate::storage::Db;

#[derive(Debug, Clone)]
pub struct StoredQuestion {
    pub item: McqItem,
    pub audit: AuditReport,
}

#[derive(Debug, Clone)]
pub struct StoredEmbedding {
    pub question_id: Uuid,
    pub vector: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChapterSummary {
    pub chapter_id: String,
    pub title: String,
    pub has_concept_pack: bool,
    pub accepted_count: usize,
    pub attempted_count: usize,
    pub total_cost_usd: f64,
}

#[derive(Debug, Clone)]
pub struct UsageEntry {
    pub chapter_id: String,
    pub tier: String,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
}

impl Db {
    pub async fn upsert_chapter(&self, doc: &ChapterDoc) -> Result<()> {
        let chapter_id = doc.chapter_id.clone();
        let title = doc.title.clone();
        let source_hash = doc.source_hash.clone();
        let doc_json = serde_json::to_string(doc)?;
        let now = Utc::now().to_rfc3339();

        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO chapters (chapter_id, title, source_hash, doc_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(chapter_id) DO UPDATE SET
                   title = excluded.title,
                   source_hash = excluded.source_hash,
                   doc_json = excluded.doc_json,
                   created_at = excluded.created_at",
                params![chapter_id, title, source_hash, doc_json, now],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn get_chapter(&self, chapter_id: &str) -> Result<Option<ChapterDoc>> {
        let chapter_id = chapter_id.to_string();
        self.with_conn(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT doc_json FROM chapters WHERE chapter_id = ?1",
                    params![chapter_id],
                    |row| row.get(0),
                )
                .optional()?;
            raw.map(|s| serde_json::from_str(&s).map_err(QgenError::from))
                .transpose()
        })
        .await
    }

    pub async fn upsert_concept_pack(&self, pack: &ConceptPack) -> Result<()> {
        let chapter_id = pack.chapter_id.clone();
        let source_hash = pack.source_hash.clone();
        let pack_json = serde_json::to_string(pack)?;
        let now = Utc::now().to_rfc3339();

        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO concept_packs (chapter_id, source_hash, pack_json, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(chapter_id) DO UPDATE SET
                   source_hash = excluded.source_hash,
                   pack_json = excluded.pack_json,
                   created_at = excluded.created_at",
                params![chapter_id, source_hash, pack_json, now],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn get_concept_pack(&self, chapter_id: &str) -> Result<Option<ConceptPack>> {
        let chapter_id = chapter_id.to_string();
        self.with_conn(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT pack_json FROM concept_packs WHERE chapter_id = ?1",
                    params![chapter_id],
                    |row| row.get(0),
                )
                .optional()?;
            raw.map(|s| serde_json::from_str(&s).map_err(QgenError::from))
                .transpose()
        })
        .await
    }

    pub async fn get_completed_slot_indices(&self, run_key: &str) -> Result<Vec<usize>> {
        let run_key = run_key.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT slot_index FROM generation_slots WHERE run_key = ?1 AND status = 'done'",
            )?;
            let rows = stmt.query_map(params![run_key], |row| row.get::<_, i64>(0))?;
            let mut indices = Vec::new();
            for row in rows {
                indices.push(usize::try_from(row?).unwrap_or(0));
            }
            Ok(indices)
        })
        .await
    }

    pub async fn clear_slot_checkpoints(
        &self,
        run_key: &str,
        rejected_only: bool,
    ) -> Result<usize> {
        let run_key = run_key.to_string();
        self.with_conn(move |conn| {
            let tx = conn.transaction()?;
            let cleared = if rejected_only {
                let mut stmt = tx.prepare(
                    "SELECT g.slot_index, g.question_id
                     FROM generation_slots g
                     LEFT JOIN questions q ON q.id = g.question_id
                     WHERE g.run_key = ?1 AND (q.status IS NULL OR q.status != 'Accepted')",
                )?;
                let targets: Vec<(i64, Option<String>)> = stmt
                    .query_map(params![&run_key], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                drop(stmt);

                for (slot_idx, qid) in &targets {
                    tx.execute(
                        "DELETE FROM generation_slots WHERE run_key = ?1 AND slot_index = ?2",
                        params![&run_key, slot_idx],
                    )?;
                    if let Some(id) = qid {
                        tx.execute("DELETE FROM questions WHERE id = ?1", params![id])?;
                    }
                }
                targets.len()
            } else {
                tx.execute(
                    "DELETE FROM questions
                     WHERE id IN (SELECT question_id FROM generation_slots WHERE run_key = ?1 AND question_id IS NOT NULL)",
                    params![&run_key],
                )?;
                tx.execute(
                    "DELETE FROM generation_slots WHERE run_key = ?1",
                    params![&run_key],
                )?
            };
            tx.commit()?;
            Ok(cleared)
        })
        .await
    }

    pub async fn list_chapter_summaries(&self) -> Result<Vec<ChapterSummary>> {
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT c.chapter_id,
                        c.title,
                        EXISTS(SELECT 1 FROM concept_packs p WHERE p.chapter_id = c.chapter_id),
                        (SELECT COUNT(*) FROM questions q WHERE q.chapter_id = c.chapter_id AND q.status = 'Accepted'),
                        (SELECT COUNT(*) FROM questions q WHERE q.chapter_id = c.chapter_id),
                        (SELECT COALESCE(SUM(u.cost_usd), 0.0) FROM usage_ledger u WHERE u.chapter_id = c.chapter_id)
                 FROM chapters c
                 ORDER BY c.created_at DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(ChapterSummary {
                    chapter_id: row.get(0)?,
                    title: row.get(1)?,
                    has_concept_pack: row.get(2)?,
                    accepted_count: row.get::<_, i64>(3)?.max(0) as usize,
                    attempted_count: row.get::<_, i64>(4)?.max(0) as usize,
                    total_cost_usd: row.get(5)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Persist generated MCQ, its 4-gate AuditReport, optional embedding (for Accepted items), and optional slot checkpoint atomically.
    pub async fn save_question_and_audit(
        &self,
        item: &McqItem,
        audit: &AuditReport,
        embedding: Option<&[f32]>,
        checkpoint: Option<(&str, &QuestionSlot)>,
    ) -> Result<()> {
        let id = item.id.to_string();
        let chapter_id = item.chapter_id.clone();
        let qtype = serde_json::to_string(&item.question_type)?;
        let status = audit_status_str(audit.final_status).to_string();
        let item_json = serde_json::to_string(item)?;
        let report_json = serde_json::to_string(audit)?;
        let now = Utc::now().to_rfc3339();
        let emb_blob = embedding.map(|v| (v.len() as i64, encode_f32_vec(v)));
        let cp = checkpoint
            .map(|(rk, slot)| {
                Ok::<_, QgenError>((
                    rk.to_string(),
                    slot.slot_index as i64,
                    serde_json::to_string(slot)?,
                ))
            })
            .transpose()?;

        self.with_conn(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO questions (id, chapter_id, question_type, status, item_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                   status = excluded.status,
                   item_json = excluded.item_json",
                params![id, chapter_id, qtype, status, item_json, now],
            )?;
            tx.execute(
                "INSERT INTO audit_logs (question_id, chapter_id, report_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(question_id) DO UPDATE SET
                   report_json = excluded.report_json,
                   updated_at = excluded.updated_at",
                params![id, chapter_id, report_json, now],
            )?;
            if let Some((dim, blob)) = emb_blob {
                tx.execute(
                    "INSERT INTO embeddings (question_id, chapter_id, dim, vector_blob)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(question_id) DO UPDATE SET
                       dim = excluded.dim,
                       vector_blob = excluded.vector_blob",
                    params![id, chapter_id, dim, blob],
                )?;
            }
            if let Some((run_key, slot_index, slot_json)) = cp {
                tx.execute(
                    "INSERT INTO generation_slots (run_key, slot_index, status, slot_json, question_id, updated_at)
                     VALUES (?1, ?2, 'done', ?3, ?4, ?5)
                     ON CONFLICT(run_key, slot_index) DO UPDATE SET
                       status = 'done',
                       question_id = excluded.question_id,
                       updated_at = excluded.updated_at",
                    params![run_key, slot_index, slot_json, id, now],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn list_questions(
        &self,
        chapter_id: &str,
        accepted_only: bool,
    ) -> Result<Vec<StoredQuestion>> {
        let chapter_id = chapter_id.to_string();
        self.with_conn(move |conn| {
            let sql = if accepted_only {
                "SELECT q.item_json, a.report_json
                 FROM questions q
                 JOIN audit_logs a ON a.question_id = q.id
                 WHERE q.chapter_id = ?1 AND q.status = 'Accepted'
                 ORDER BY q.created_at ASC"
            } else {
                "SELECT q.item_json, a.report_json
                 FROM questions q
                 JOIN audit_logs a ON a.question_id = q.id
                 WHERE q.chapter_id = ?1
                 ORDER BY q.created_at ASC"
            };
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map(params![chapter_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (item_json, report_json) = row?;
                out.push(StoredQuestion {
                    item: serde_json::from_str(&item_json)?,
                    audit: serde_json::from_str(&report_json)?,
                });
            }
            Ok(out)
        })
        .await
    }

    pub async fn list_accepted_embeddings(&self, chapter_id: &str) -> Result<Vec<StoredEmbedding>> {
        let chapter_id = chapter_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT e.question_id, e.vector_blob
                 FROM embeddings e
                 JOIN questions q ON q.id = e.question_id
                 WHERE e.chapter_id = ?1 AND q.status = 'Accepted'",
            )?;
            let rows = stmt.query_map(params![chapter_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id_str, blob) = row?;
                let question_id = Uuid::parse_str(&id_str).map_err(|e| {
                    QgenError::SchemaValidation(format!(
                        "Invalid UUID '{id_str}' in embeddings: {e}"
                    ))
                })?;
                out.push(StoredEmbedding {
                    question_id,
                    vector: decode_f32_vec(&blob)?,
                });
            }
            Ok(out)
        })
        .await
    }

    pub async fn record_usage(&self, entry: UsageEntry) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO usage_ledger (chapter_id, tier, model, prompt_tokens, completion_tokens, cost_usd, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    entry.chapter_id,
                    entry.tier,
                    entry.model,
                    entry.prompt_tokens as i64,
                    entry.completion_tokens as i64,
                    entry.cost_usd,
                    now
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn get_chapter_telemetry(&self, chapter_id: &str) -> Result<TelemetrySummary> {
        let chapter_id = chapter_id.to_string();
        self.with_conn(move |conn| {
            let mut counts: HashMap<String, usize> = HashMap::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT status, COUNT(*) FROM questions WHERE chapter_id = ?1 GROUP BY status",
                )?;
                let rows = stmt.query_map(params![chapter_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?;
                for row in rows {
                    let (status, cnt) = row?;
                    counts.insert(status, cnt.max(0) as usize);
                }
            }

            let (prompt_tokens, completion_tokens, cost_usd): (i64, i64, f64) = conn.query_row(
                "SELECT COALESCE(SUM(prompt_tokens), 0),
                        COALESCE(SUM(completion_tokens), 0),
                        COALESCE(SUM(cost_usd), 0.0)
                 FROM usage_ledger
                 WHERE chapter_id = ?1",
                params![chapter_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;

            let accepted = *counts.get("Accepted").unwrap_or(&0);
            let rejected_math = *counts.get("RejectedMath").unwrap_or(&0);
            let rejected_blind_solve = *counts.get("RejectedBlindSolve").unwrap_or(&0);
            let rejected_critic = *counts.get("RejectedCritic").unwrap_or(&0);
            let rejected_duplicate = *counts.get("RejectedDuplicate").unwrap_or(&0);
            let total_attempted = accepted
                + rejected_math
                + rejected_blind_solve
                + rejected_critic
                + rejected_duplicate;

            Ok(TelemetrySummary {
                total_attempted,
                accepted,
                rejected_math,
                rejected_blind_solve,
                rejected_critic,
                rejected_duplicate,
                acceptance_rate: if total_attempted == 0 {
                    0.0
                } else {
                    accepted as f64 / total_attempted as f64
                },
                total_cost_usd: cost_usd,
                cost_per_accepted_usd: (accepted > 0).then(|| cost_usd / accepted as f64),
                total_prompt_tokens: prompt_tokens.max(0) as u64,
                total_completion_tokens: completion_tokens.max(0) as u64,
            })
        })
        .await
    }
}

fn audit_status_str(status: AuditStatus) -> &'static str {
    match status {
        AuditStatus::Accepted => "Accepted",
        AuditStatus::RejectedMath => "RejectedMath",
        AuditStatus::RejectedBlindSolve => "RejectedBlindSolve",
        AuditStatus::RejectedCritic => "RejectedCritic",
        AuditStatus::RejectedDuplicate => "RejectedDuplicate",
    }
}

fn encode_f32_vec(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &x in vec {
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    bytes
}

fn decode_f32_vec(bytes: &[u8]) -> Result<Vec<f32>> {
    if bytes.len() % 4 != 0 {
        return Err(QgenError::SchemaValidation(format!(
            "Corrupt embedding blob length: {} bytes",
            bytes.len()
        )));
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::schemas::audit::{AuditReport, AuditStatus, CriticScore, MathCheckResult};
    use crate::schemas::blueprint::{BloomLevel, Difficulty, QuestionSlot};
    use crate::schemas::document::{ChapterDoc, Section};
    use crate::schemas::knowledge::{ConceptNode, ConceptPack};
    use crate::schemas::question::{McqItem, OptionItem, QuestionPayload, QuestionType};

    #[tokio::test]
    async fn sqlite_roundtrip_for_all_entities() {
        let db = Db::open_in_memory().await.unwrap();

        let doc = ChapterDoc {
            chapter_id: "ch_test".into(),
            title: "Test Chapter".into(),
            source_path: "sample.md".into(),
            source_hash: "hash123".into(),
            sections: vec![Section {
                id: "S01".into(),
                heading: "Intro".into(),
                level: 1,
                parent_headings: vec![],
                body: "Body".into(),
                table_ids: vec![],
                formula_ids: vec![],
            }],
            tables: vec![],
            formulas: vec![],
        };
        db.upsert_chapter(&doc).await.unwrap();
        assert_eq!(db.get_chapter("ch_test").await.unwrap(), Some(doc));

        let pack = ConceptPack {
            chapter_id: "ch_test".into(),
            chapter_title: "Test Chapter".into(),
            source_hash: "hash123".into(),
            concepts: vec![ConceptNode {
                id: "C01".into(),
                title: "Concept 1".into(),
                section_ref: "S01".into(),
                core_explanation: "Explanation".into(),
                edge_cases_and_exceptions: vec![],
                common_misconceptions: vec![],
                prerequisite_ids: vec![],
                related_ids: vec![],
            }],
            formulas: vec![],
            causal_links: vec![],
            data_tables: vec![],
        };
        db.upsert_concept_pack(&pack).await.unwrap();
        assert_eq!(db.get_concept_pack("ch_test").await.unwrap(), Some(pack));

        let qid = Uuid::new_v4();
        let item = McqItem {
            id: qid,
            chapter_id: "ch_test".into(),
            question_type: QuestionType::ConceptualCase,
            bloom_level: BloomLevel::Analyze,
            difficulty: Difficulty::Hard,
            tested_concept_ids: vec!["C01".into()],
            stem: "Why does X happen?".into(),
            payload: QuestionPayload::ConceptualCase { scenario: None },
            options: [
                OptionItem {
                    label: 'A',
                    text: "Because Y".into(),
                    is_correct: true,
                    distractor_misconception: None,
                },
                OptionItem {
                    label: 'B',
                    text: "Because Z".into(),
                    is_correct: false,
                    distractor_misconception: Some("M1".into()),
                },
                OptionItem {
                    label: 'C',
                    text: "Because W".into(),
                    is_correct: false,
                    distractor_misconception: Some("M2".into()),
                },
                OptionItem {
                    label: 'D',
                    text: "Because Q".into(),
                    is_correct: false,
                    distractor_misconception: Some("M3".into()),
                },
            ],
            correct_label: 'A',
            detailed_explanation: "Y causes X".into(),
        };
        let audit = AuditReport {
            math_check: Some(MathCheckResult {
                passed: true,
                computed_value: None,
                error: None,
            }),
            blind_solve: None,
            critic_score: Some(CriticScore {
                stem_clarity: 9.0,
                distractor_plausibility: 9.0,
                cognitive_rigor: 9.0,
                syllabus_grounding: 9.0,
                explanation_quality: 9.0,
                weighted_average: 9.0,
                actionable_flaws: vec![],
            }),
            refinement_attempts: 0,
            final_status: AuditStatus::Accepted,
        };
        let slot = QuestionSlot {
            slot_index: 0,
            question_type: QuestionType::ConceptualCase,
            bloom_level: BloomLevel::Analyze,
            difficulty: Difficulty::Hard,
            target_concept_ids: vec!["C01".into()],
            target_formula_ids: vec![],
            target_table_ids: vec![],
            focus_hint: None,
        };
        let emb = vec![0.1_f32, -0.5, 0.8];

        db.save_question_and_audit(&item, &audit, Some(&emb), Some(("run1", &slot)))
            .await
            .unwrap();

        let stored = db.list_questions("ch_test", true).await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].item, item);
        assert_eq!(stored[0].audit, audit);

        let embs = db.list_accepted_embeddings("ch_test").await.unwrap();
        assert_eq!(embs.len(), 1);
        assert_eq!(embs[0].question_id, qid);
        assert_eq!(embs[0].vector, emb);

        assert_eq!(
            db.get_completed_slot_indices("run1").await.unwrap(),
            vec![0]
        );

        db.record_usage(UsageEntry {
            chapter_id: "ch_test".into(),
            tier: "Reasoning".into(),
            model: "gpt-4o".into(),
            prompt_tokens: 100,
            completion_tokens: 50,
            cost_usd: 0.0125,
        })
        .await
        .unwrap();

        let tel = db.get_chapter_telemetry("ch_test").await.unwrap();
        assert_eq!(tel.accepted, 1);
        assert_eq!(tel.total_prompt_tokens, 100);
        assert!((tel.total_cost_usd - 0.0125).abs() < 1e-9);

        let summaries = db.list_chapter_summaries().await.unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].chapter_id, "ch_test");
        assert!(summaries[0].has_concept_pack);
        assert_eq!(summaries[0].accepted_count, 1);

        // Save a rejected slot 1 on run1, verify retry_rejected clears only slot 1 while keeping slot 0.
        let mut rej_item = item.clone();
        rej_item.id = Uuid::new_v4();
        let rej_audit = AuditReport {
            math_check: None,
            blind_solve: None,
            critic_score: None,
            refinement_attempts: 0,
            final_status: AuditStatus::RejectedCritic,
        };
        let mut slot1 = slot.clone();
        slot1.slot_index = 1;
        db.save_question_and_audit(&rej_item, &rej_audit, None, Some(("run1", &slot1)))
            .await
            .unwrap();

        let cleared_rej = db.clear_slot_checkpoints("run1", true).await.unwrap();
        assert_eq!(cleared_rej, 1);
        assert_eq!(
            db.get_completed_slot_indices("run1").await.unwrap(),
            vec![0]
        );
        assert_eq!(db.list_questions("ch_test", false).await.unwrap().len(), 1);

        let cleared_all = db.clear_slot_checkpoints("run1", false).await.unwrap();
        assert_eq!(cleared_all, 1);
        assert!(db
            .get_completed_slot_indices("run1")
            .await
            .unwrap()
            .is_empty());
    }
}
