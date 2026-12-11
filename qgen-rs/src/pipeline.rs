use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use futures::stream::{self, StreamExt};
use indicatif::{ProgressBar, ProgressStyle};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tracing::{info, warn};
use uuid::Uuid;

use crate::blueprint::planner::plan_slots;
use crate::blueprint::{blueprint_hash, load_blueprint};
use crate::config::AppConfig;
use crate::error::{QgenError, Result};
use crate::export::{export_chapter, ExportFormat};
use crate::generators::typed::SHARED_RULES;
use crate::generators::{
    generate_for_slot, load_prompt_env, read_prompt_or_builtin, template_for_type,
};
use crate::ingestion::splitter::split_chapter_into_windows;
use crate::ingestion::{extract_chapter_with_options, sha256_file_bounded, PdfExtractOptions};
use crate::knowledge::extractor::extract_concept_pack;
use crate::llm::{schema_for_openai, LlmProvider, RouterLlmProvider, VisionOcr};
use crate::schemas::audit::{AuditReport, AuditStatus, CriticScore, TelemetrySummary};
use crate::schemas::blueprint::QuestionSlot;
use crate::schemas::document::ChapterDoc;
use crate::schemas::knowledge::ConceptPack;
use crate::schemas::question::McqItem;
use crate::security::{
    validate_chapter_id, validate_output_path, MAX_CHAPTER_BYTES, MAX_PDF_BYTES,
    MAX_QUESTIONS_PER_RUN,
};
use crate::storage::Db;
use crate::verification::dedup::{DEFAULT_DEDUP_THRESHOLD, DEFAULT_LEXICAL_DEDUP_THRESHOLD};
use crate::verification::{critic, dedup, math_sandbox, verify_and_persist_item, QaContext};

pub async fn ingest_chapter_to_db(
    db: &Db,
    path: &Path,
    chapter_id: &str,
    ocr_provider: Option<&dyn VisionOcr>,
) -> Result<ChapterDoc> {
    ingest_chapter_to_db_with_options(
        db,
        path,
        chapter_id,
        ocr_provider,
        &PdfExtractOptions::default(),
    )
    .await
}

pub async fn ingest_chapter_to_db_with_options(
    db: &Db,
    path: &Path,
    chapter_id: &str,
    ocr_provider: Option<&dyn VisionOcr>,
    pdf_opts: &PdfExtractOptions,
) -> Result<ChapterDoc> {
    validate_chapter_id(chapter_id)?;
    if !path.exists() {
        return Err(QgenError::NotFound(format!(
            "Chapter file not found: {}",
            path.display()
        )));
    }
    let is_pdf = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let max_bytes = if is_pdf {
        MAX_PDF_BYTES
    } else {
        MAX_CHAPTER_BYTES
    };
    let file_hash = sha256_file_bounded(path, max_bytes)?;
    let current_hash = pdf_opts.effective_source_hash(&file_hash);

    if let Some(existing) = db.get_chapter(chapter_id).await? {
        if existing.source_hash == current_hash {
            info!(chapter_id, "Using cached ChapterDoc (matching source_hash)");
            return Ok(existing);
        }
    }

    let doc = extract_chapter_with_options(path, chapter_id, ocr_provider, pdf_opts).await?;
    db.upsert_chapter(&doc).await?;
    info!(
        chapter_id,
        sections = doc.sections.len(),
        tables = doc.tables.len(),
        formulas = doc.formulas.len(),
        "Ingested and persisted ChapterDoc"
    );
    Ok(doc)
}

pub async fn prepare_analyze_bundle(
    db: &Db,
    chapter_id: &str,
    prompts_dir: &Path,
) -> Result<Value> {
    validate_chapter_id(chapter_id)?;
    let doc = db.get_chapter(chapter_id).await?.ok_or_else(|| {
        QgenError::NotFound(format!(
            "Chapter '{chapter_id}' is not ingested yet. Run `qgen ingest` first."
        ))
    })?;
    let windows = split_chapter_into_windows(&doc, 3000);
    let template_src = read_prompt_or_builtin(prompts_dir, "concept_extract.j2")?;

    Ok(json!({
        "mode": "agent_action_required",
        "stage": "analyze",
        "chapter_id": doc.chapter_id,
        "title": doc.title,
        "source_hash": doc.source_hash,
        "window_count": windows.len(),
        "tables_detected": doc.tables,
        "formulas_detected": doc.formulas,
        "windows": windows,
        "prompt_template": template_src,
        "concept_pack_schema": schema_for_openai::<ConceptPack>(),
        "instruction": "No external LLM model is configured. Extract ConceptPack JSON from these windows following prompt_template and schema, then call qgen_analyze (or `qgen analyze --import-concepts <file>`) with concept_pack."
    }))
}

pub async fn import_concept_pack_in_db(
    db: &Db,
    chapter_id: &str,
    mut pack: ConceptPack,
) -> Result<ConceptPack> {
    validate_chapter_id(chapter_id)?;
    let doc = db.get_chapter(chapter_id).await?.ok_or_else(|| {
        QgenError::NotFound(format!(
            "Chapter '{chapter_id}' is not ingested yet. Run `qgen ingest` first."
        ))
    })?;
    pack.chapter_id = doc.chapter_id.clone();
    if pack.chapter_title.trim().is_empty() {
        pack.chapter_title = doc.title.clone();
    }
    pack.source_hash = doc.source_hash.clone();
    if pack.data_tables.is_empty() && !doc.tables.is_empty() {
        pack.data_tables = doc.tables.clone();
    }
    pack.prune_dangling_links();
    pack.validate()?;
    db.upsert_concept_pack(&pack).await?;
    info!(
        chapter_id,
        concepts = pack.concepts.len(),
        formulas = pack.formulas.len(),
        causal_links = pack.causal_links.len(),
        "Validated and cached imported ConceptPack"
    );
    Ok(pack)
}

pub async fn analyze_chapter_in_db<L: LlmProvider + ?Sized>(
    db: &Db,
    llm: &L,
    chapter_id: &str,
    prompts_dir: &Path,
    max_concurrency: usize,
) -> Result<ConceptPack> {
    validate_chapter_id(chapter_id)?;
    let doc = db.get_chapter(chapter_id).await?.ok_or_else(|| {
        QgenError::NotFound(format!(
            "Chapter '{chapter_id}' is not ingested yet. Run `qgen ingest` first."
        ))
    })?;

    if let Some(existing) = db.get_concept_pack(chapter_id).await? {
        if existing.source_hash == doc.source_hash {
            info!(
                chapter_id,
                "Using cached ConceptPack (matching source_hash)"
            );
            return Ok(existing);
        }
    }

    let pack = extract_concept_pack(&doc, llm, prompts_dir, max_concurrency).await?;
    db.upsert_concept_pack(&pack).await?;
    info!(
        chapter_id,
        concepts = pack.concepts.len(),
        formulas = pack.formulas.len(),
        causal_links = pack.causal_links.len(),
        "Analyzed and cached ConceptPack"
    );
    Ok(pack)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GenerateOptions {
    pub show_progress: bool,
    pub retry_rejected: bool,
    pub force: bool,
}

pub async fn generate_and_verify<L: LlmProvider + ?Sized>(
    db: &Db,
    llm: &L,
    config: &AppConfig,
    chapter_id: &str,
    blueprint_path: &Path,
    count: usize,
    show_progress: bool,
) -> Result<TelemetrySummary> {
    generate_and_verify_with_options(
        db,
        llm,
        config,
        chapter_id,
        blueprint_path,
        count,
        GenerateOptions {
            show_progress,
            ..Default::default()
        },
    )
    .await
}

pub async fn generate_and_verify_with_options<L: LlmProvider + ?Sized>(
    db: &Db,
    llm: &L,
    config: &AppConfig,
    chapter_id: &str,
    blueprint_path: &Path,
    count: usize,
    opts: GenerateOptions,
) -> Result<TelemetrySummary> {
    validate_chapter_id(chapter_id)?;
    if count == 0 || count > MAX_QUESTIONS_PER_RUN {
        return Err(QgenError::Blueprint(format!(
            "Question count {count} must be within 1..={MAX_QUESTIONS_PER_RUN}"
        )));
    }
    let pack = db.get_concept_pack(chapter_id).await?.ok_or_else(|| {
        QgenError::NotFound(format!(
            "ConceptPack for '{chapter_id}' not found. Run `qgen analyze` first."
        ))
    })?;

    let mut pending =
        resolve_pending_slots(db, chapter_id, &pack, blueprint_path, count, opts).await?;
    let blueprint = load_blueprint(blueprint_path)?;
    let bp_hash = blueprint_hash(&blueprint)?;
    let run_key = format!("{chapter_id}:{bp_hash}:{count}");

    info!(
        chapter_id,
        total_slots = count,
        remaining = pending.len(),
        "Starting generation + 4-gate QA verification"
    );

    if pending.is_empty() {
        return db.get_chapter_telemetry(chapter_id).await;
    }

    pending.sort_by_key(|s| s.slot_index);

    let env = Arc::new(load_prompt_env(&config.prompts_dir)?);
    let dedup_lock = Arc::new(Mutex::new(()));
    let pb = if opts.show_progress {
        let bar = ProgressBar::new(pending.len() as u64);
        bar.set_style(
            ProgressStyle::with_template(
                "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {pos}/{len} slots",
            )
            .unwrap_or_else(|_| ProgressStyle::default_bar()),
        );
        Some(bar)
    } else {
        None
    };

    let mut stream = stream::iter(pending)
        .map(|slot| {
            let env = Arc::clone(&env);
            let dedup_lock = Arc::clone(&dedup_lock);
            let pack = &pack;
            let blueprint = &blueprint;
            let run_key = &run_key;
            async move {
                let item = generate_for_slot(&env, llm, pack, &slot).await?;
                let ctx = QaContext {
                    env: &env,
                    llm,
                    db,
                    dedup_lock: &dedup_lock,
                    pack,
                    blueprint,
                };
                verify_and_persist_item(&ctx, item, Some((run_key.as_str(), &slot))).await?;
                Ok::<_, QgenError>(())
            }
        })
        .buffer_unordered(config.max_concurrency.max(1));

    while let Some(res) = stream.next().await {
        res?;
        if let Some(bar) = &pb {
            bar.inc(1);
        }
    }

    if let Some(bar) = pb {
        bar.finish_with_message("Generation & QA complete");
    }

    db.get_chapter_telemetry(chapter_id).await
}

async fn resolve_pending_slots(
    db: &Db,
    chapter_id: &str,
    pack: &ConceptPack,
    blueprint_path: &Path,
    count: usize,
    opts: GenerateOptions,
) -> Result<Vec<QuestionSlot>> {
    let blueprint = load_blueprint(blueprint_path)?;
    let bp_hash = blueprint_hash(&blueprint)?;
    let run_key = format!("{chapter_id}:{bp_hash}:{count}");

    if opts.force {
        let cleared = db.clear_slot_checkpoints(&run_key, false).await?;
        info!(
            chapter_id,
            cleared, "Cleared all slot checkpoints (--force)"
        );
    } else if opts.retry_rejected {
        let cleared = db.clear_slot_checkpoints(&run_key, true).await?;
        info!(
            chapter_id,
            cleared, "Cleared rejected slot checkpoints (--retry-rejected)"
        );
    }

    let slots = plan_slots(pack, &blueprint, count)?;
    let completed: HashSet<usize> = db
        .get_completed_slot_indices(&run_key)
        .await?
        .into_iter()
        .collect();
    Ok(slots
        .into_iter()
        .filter(|s| !completed.contains(&s.slot_index))
        .collect())
}

pub async fn prepare_generate_bundle(
    db: &Db,
    prompts_dir: &Path,
    chapter_id: &str,
    blueprint_path: &Path,
    count: usize,
    opts: GenerateOptions,
) -> Result<Value> {
    validate_chapter_id(chapter_id)?;
    if count == 0 || count > MAX_QUESTIONS_PER_RUN {
        return Err(QgenError::Blueprint(format!(
            "Question count {count} must be within 1..={MAX_QUESTIONS_PER_RUN}"
        )));
    }
    let pack = db.get_concept_pack(chapter_id).await?.ok_or_else(|| {
        QgenError::NotFound(format!(
            "ConceptPack for '{chapter_id}' not found. Run `qgen analyze` first."
        ))
    })?;
    let blueprint = load_blueprint(blueprint_path)?;
    let pending = resolve_pending_slots(db, chapter_id, &pack, blueprint_path, count, opts).await?;

    let mut type_templates = BTreeMap::new();
    for slot in &pending {
        let key = format!("{:?}", slot.question_type);
        type_templates.entry(key).or_insert(read_prompt_or_builtin(
            prompts_dir,
            template_for_type(slot.question_type),
        )?);
    }

    Ok(json!({
        "mode": "agent_action_required",
        "stage": "generate",
        "chapter_id": chapter_id,
        "blueprint": blueprint.name,
        "total_slots": count,
        "pending_count": pending.len(),
        "pending_slots": pending,
        "concept_pack": pack,
        "shared_rules": SHARED_RULES,
        "type_templates": type_templates,
        "mcq_item_schema": schema_for_openai::<McqItem>(),
        "instruction": "No external LLM model is configured. Generate one grounded McqItem per pending slot (matching question_type, bloom_level, difficulty, tested_concept_ids, A..D options, rhai_verification_script for numerical items, and distractor_misconception for all 3 distractors), then submit via qgen_generate (`questions: [...]`) or `qgen generate --import-questions <file>` for Rhai math, deterministic critic, dedup, and SQLite persistence."
    }))
}

/// Validate and run deterministic QA gates (structural schema, Gate 1 Rhai math, Gate 3 hard-rejects, Gate 4 dedup)
/// on pre-generated `McqItem`s supplied by a host agent or CLI JSON import, then persist to SQLite.
pub async fn verify_and_import_items(
    db: &Db,
    llm_opt: Option<&RouterLlmProvider>,
    chapter_id: &str,
    items: Vec<McqItem>,
) -> Result<TelemetrySummary> {
    validate_chapter_id(chapter_id)?;
    if items.is_empty() {
        return Err(QgenError::Config(
            "Imported questions list must not be empty".to_string(),
        ));
    }
    if items.len() > MAX_QUESTIONS_PER_RUN {
        return Err(QgenError::Config(format!(
            "Imported question count {} exceeds limit ({MAX_QUESTIONS_PER_RUN})",
            items.len()
        )));
    }
    let pack = db.get_concept_pack(chapter_id).await?.ok_or_else(|| {
        QgenError::NotFound(format!(
            "ConceptPack for '{chapter_id}' not found. Run `qgen analyze` first."
        ))
    })?;
    let valid_ids = pack.concept_ids();
    let mut normalized = items;
    for (idx, item) in normalized.iter_mut().enumerate() {
        if item.id.is_nil() {
            item.id = Uuid::new_v4();
        }
        item.chapter_id = chapter_id.to_string();
        item.validate_structure(Some(&valid_ids)).map_err(|e| {
            QgenError::SchemaValidation(format!("Imported item #{} invalid: {e}", idx + 1))
        })?;
    }

    warn!(
        chapter_id,
        count = normalized.len(),
        "Verifying imported items with Gate 1 (Rhai math), Gate 3 deterministic rules, and Gate 4 dedup; LLM Blind Solver & Rubric Critic skipped without external LLM"
    );

    for item in normalized {
        let math_res = math_sandbox::verify_item_math(&item);
        if !math_res.passed {
            let report = AuditReport {
                math_check: Some(math_res),
                blind_solve: None,
                critic_score: None,
                refinement_attempts: 0,
                final_status: AuditStatus::RejectedMath,
            };
            db.save_question_and_audit(&item, &report, None, None)
                .await?;
            continue;
        }

        if let Some(reason) = critic::deterministic_hard_reject_reason(&item) {
            let report = AuditReport {
                math_check: Some(math_res),
                blind_solve: None,
                critic_score: Some(CriticScore::hard_reject(reason)),
                refinement_attempts: 0,
                final_status: AuditStatus::RejectedCritic,
            };
            db.save_question_and_audit(&item, &report, None, None)
                .await?;
            continue;
        }

        if let Some(llm) = llm_opt.filter(|l| crate::llm::LlmProvider::has_embed_model(*l)) {
            let embedding = dedup::compute_item_embedding(llm, &item).await?;
            let (is_dup, _) =
                dedup::check_against_accepted(db, chapter_id, &embedding, DEFAULT_DEDUP_THRESHOLD)
                    .await?;
            let status = if is_dup {
                AuditStatus::RejectedDuplicate
            } else {
                AuditStatus::Accepted
            };
            let report = AuditReport {
                math_check: Some(math_res),
                blind_solve: None,
                critic_score: None,
                refinement_attempts: 0,
                final_status: status,
            };
            let save_emb = (status == AuditStatus::Accepted).then_some(embedding.as_slice());
            db.save_question_and_audit(&item, &report, save_emb, None)
                .await?;
        } else {
            let (is_dup, _) = dedup::check_lexical_against_accepted(
                db,
                chapter_id,
                &item,
                DEFAULT_LEXICAL_DEDUP_THRESHOLD,
            )
            .await?;
            let status = if is_dup {
                AuditStatus::RejectedDuplicate
            } else {
                AuditStatus::Accepted
            };
            let report = AuditReport {
                math_check: Some(math_res),
                blind_solve: None,
                critic_score: None,
                refinement_attempts: 0,
                final_status: status,
            };
            db.save_question_and_audit(&item, &report, None, None)
                .await?;
        }
    }

    db.get_chapter_telemetry(chapter_id).await
}

pub async fn export_all_formats(db: &Db, chapter_id: &str, out_dir: &Path) -> Result<()> {
    validate_output_path(out_dir)?;
    tokio::fs::create_dir_all(out_dir).await?;
    export_chapter(
        db,
        chapter_id,
        ExportFormat::Json,
        &out_dir.join("questions.json"),
    )
    .await?;
    export_chapter(
        db,
        chapter_id,
        ExportFormat::QaJson,
        &out_dir.join("qa_questions.json"),
    )
    .await?;
    export_chapter(
        db,
        chapter_id,
        ExportFormat::Markdown,
        &out_dir.join("exam.md"),
    )
    .await?;
    export_chapter(db, chapter_id, ExportFormat::Csv, &out_dir.join("anki.csv")).await?;
    export_chapter(
        db,
        chapter_id,
        ExportFormat::Agririse,
        &out_dir.join("agririse_questions.json"),
    )
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_full_pipeline<L: LlmProvider>(
    db: &Db,
    llm: &L,
    config: &AppConfig,
    chapter_path: &Path,
    chapter_id: &str,
    blueprint_path: &Path,
    count: usize,
    out_dir: &Path,
    show_progress: bool,
) -> Result<TelemetrySummary> {
    run_full_pipeline_with_options(
        db,
        llm,
        config,
        chapter_path,
        chapter_id,
        blueprint_path,
        count,
        out_dir,
        GenerateOptions {
            show_progress,
            ..Default::default()
        },
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_full_pipeline_with_options<L: LlmProvider>(
    db: &Db,
    llm: &L,
    config: &AppConfig,
    chapter_path: &Path,
    chapter_id: &str,
    blueprint_path: &Path,
    count: usize,
    out_dir: &Path,
    opts: GenerateOptions,
) -> Result<TelemetrySummary> {
    run_full_pipeline_with_pdf_options(
        db,
        llm,
        config,
        chapter_path,
        chapter_id,
        blueprint_path,
        count,
        out_dir,
        opts,
        &PdfExtractOptions::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_full_pipeline_with_pdf_options<L: LlmProvider>(
    db: &Db,
    llm: &L,
    config: &AppConfig,
    chapter_path: &Path,
    chapter_id: &str,
    blueprint_path: &Path,
    count: usize,
    out_dir: &Path,
    opts: GenerateOptions,
    pdf_opts: &PdfExtractOptions,
) -> Result<TelemetrySummary> {
    validate_chapter_id(chapter_id)?;
    validate_output_path(out_dir)?;
    ingest_chapter_to_db_with_options(db, chapter_path, chapter_id, Some(llm), pdf_opts).await?;
    analyze_chapter_in_db(
        db,
        llm,
        chapter_id,
        &config.prompts_dir,
        config.max_concurrency,
    )
    .await?;
    let telemetry =
        generate_and_verify_with_options(db, llm, config, chapter_id, blueprint_path, count, opts)
            .await?;

    export_all_formats(db, chapter_id, out_dir).await?;

    Ok(telemetry)
}

pub fn derive_chapter_id_with_pdf_opts(path: &Path, opts: &PdfExtractOptions) -> String {
    let base = derive_chapter_id(path);
    let suffix_raw = opts
        .chapter
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| opts.pages.as_deref().filter(|s| !s.trim().is_empty()));
    let Some(raw) = suffix_raw else {
        return base;
    };
    let clean_suffix: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("{base}_{clean_suffix}").chars().take(128).collect()
}

pub fn derive_chapter_id(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("chapter");
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if clean.is_empty() {
        "chapter".to_string()
    } else {
        clean
    }
}
