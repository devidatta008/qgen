use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::debug;

use crate::config::{AppConfig, RuntimeOverrides};
use crate::error::{QgenError, Result};
use crate::export::agririse::{self, AgririseExportOptions};
use crate::export::{
    csv, export_chapter_with_options, json as json_exp, markdown, qa, ExportFormat,
};
use crate::ingestion::PdfExtractOptions;
use crate::llm::tracker::UsageTracker;
use crate::llm::{RouterLlmProvider, VisionOcr};
use crate::pipeline::{
    analyze_chapter_in_db, derive_chapter_id_with_pdf_opts, export_all_formats,
    generate_and_verify_with_options, import_concept_pack_in_db, ingest_chapter_to_db_with_options,
    prepare_analyze_bundle, prepare_generate_bundle, run_full_pipeline_with_pdf_options,
    verify_and_import_items, GenerateOptions,
};
use crate::schemas::knowledge::ConceptPack;
use crate::schemas::question::McqItem;
use crate::security::{
    validate_chapter_id, validate_max_cost, validate_output_path, MAX_QUESTIONS_PER_RUN,
};
use crate::storage::Db;

const MAX_MCP_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct JsonRpcReq {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

pub async fn run_stdio_server(config: AppConfig, db: Db) -> Result<()> {
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();

    loop {
        match read_bounded_line(&mut stdin, MAX_MCP_LINE_BYTES).await? {
            None => break,
            Some(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(resp) = handle_mcp_line(trimmed, &config, &db).await {
                    let serialized = serde_json::to_string(&resp)?;
                    stdout.write_all(serialized.as_bytes()).await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                }
            }
        }
    }

    Ok(())
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
            };
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(nl_pos + 1) > max_bytes {
                return Err(QgenError::Config(format!(
                    "MCP JSON-RPC line exceeded maximum length ({max_bytes} bytes)"
                )));
            }
            buf.extend_from_slice(&available[..=nl_pos]);
            reader.consume(nl_pos + 1);
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
        let len = available.len();
        if buf.len().saturating_add(len) > max_bytes {
            return Err(QgenError::Config(format!(
                "MCP JSON-RPC line exceeded maximum length ({max_bytes} bytes)"
            )));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

pub async fn handle_mcp_line(line: &str, config: &AppConfig, db: &Db) -> Option<Value> {
    let req: JsonRpcReq = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("Invalid JSON-RPC payload: {e}") }
            }));
        }
    };

    let id = req.id?;
    debug!(method = %req.method, "Handling MCP JSON-RPC request");

    let response = match req.method.as_str() {
        "initialize" => {
            let client_ver = req
                .params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            let negotiated = match client_ver {
                "2025-03-26" | "2024-11-05" => client_ver,
                _ => "2024-11-05",
            };
            Ok(json!({
                "protocolVersion": negotiated,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "qgen-rs",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let name = req.params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            let call_res = dispatch_tool(name, args, config, db).await;
            Ok(match call_res {
                Ok(text) => json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": false
                }),
                Err(err) => json!({
                    "content": [{ "type": "text", "text": err.to_string() }],
                    "isError": true
                }),
            })
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    };

    Some(match response {
        Ok(result) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
    })
}

async fn dispatch_tool(
    name: &str,
    args: Value,
    base_config: &AppConfig,
    db: &Db,
) -> Result<String> {
    let mut base_with_ov = base_config.clone();
    base_with_ov.apply_overrides(&extract_overrides(&args))?;

    match name {
        "qgen_ingest" => {
            let path = req_path(&args, "path")?;
            let pdf_opts = PdfExtractOptions {
                chapter: opt_str(&args, "chapter"),
                pages: opt_str(&args, "pages"),
            };
            let chapter_id = opt_str(&args, "chapter_id")
                .unwrap_or_else(|| derive_chapter_id_with_pdf_opts(&path, &pdf_opts));
            let tracker = UsageTracker::new(None);
            let ocr_llm = RouterLlmProvider::new(
                base_with_ov.clone(),
                tracker,
                Some(db.clone()),
                &chapter_id,
            )
            .ok()
            .filter(|_| has_configured_model(&base_with_ov.fast.model));
            let doc = ingest_chapter_to_db_with_options(
                db,
                &path,
                &chapter_id,
                ocr_llm.as_ref().map(|p| p as &dyn VisionOcr),
                &pdf_opts,
            )
            .await?;
            Ok(serde_json::to_string_pretty(&json!({
                "chapter_id": doc.chapter_id,
                "title": doc.title,
                "sections": doc.sections.len(),
                "tables": doc.tables.len(),
                "formulas": doc.formulas.len(),
                "source_hash": doc.source_hash
            }))?)
        }
        "qgen_analyze" => {
            let chapter_id = req_str(&args, "chapter_id")?;
            if let Some(pack) = opt_typed_arg::<ConceptPack>(&args, "concept_pack")? {
                let saved = import_concept_pack_in_db(db, &chapter_id, pack).await?;
                return Ok(serde_json::to_string_pretty(&json!({
                    "chapter_id": saved.chapter_id,
                    "concepts": saved.concepts.len(),
                    "formulas": saved.formulas.len(),
                    "causal_links": saved.causal_links.len(),
                    "data_tables": saved.data_tables.len()
                }))?);
            }
            if !has_configured_model(&base_with_ov.fast.model) {
                let bundle =
                    prepare_analyze_bundle(db, &chapter_id, &base_with_ov.prompts_dir).await?;
                return Ok(serde_json::to_string_pretty(&bundle)?);
            }
            let tracker = UsageTracker::new(None);
            let llm = RouterLlmProvider::new(
                base_with_ov.clone(),
                tracker,
                Some(db.clone()),
                &chapter_id,
            )?;
            let pack = analyze_chapter_in_db(
                db,
                &llm,
                &chapter_id,
                &base_with_ov.prompts_dir,
                base_with_ov.max_concurrency,
            )
            .await?;
            Ok(serde_json::to_string_pretty(&json!({
                "chapter_id": pack.chapter_id,
                "concepts": pack.concepts.len(),
                "formulas": pack.formulas.len(),
                "causal_links": pack.causal_links.len(),
                "data_tables": pack.data_tables.len()
            }))?)
        }
        "qgen_generate" => {
            let chapter_id = req_str(&args, "chapter_id")?;
            validate_chapter_id(&chapter_id)?;
            let bp = PathBuf::from(
                opt_str(&args, "blueprint").unwrap_or_else(|| "default_exam".to_string()),
            );
            let count = parse_count(&args)?;
            let max_cost = parse_max_cost(&args)?;
            let retry_rejected = args
                .get("retry_rejected")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
            let format = parse_format(opt_str(&args, "format").as_deref())?;
            let gen_opts = GenerateOptions {
                show_progress: false,
                retry_rejected,
                force,
            };

            let mut cfg = base_with_ov;
            cfg.max_cost_usd = max_cost;

            if let Some(items) = opt_typed_arg::<Vec<McqItem>>(&args, "questions")? {
                let tracker = UsageTracker::new(max_cost);
                let llm_opt =
                    RouterLlmProvider::new(cfg.clone(), tracker, Some(db.clone()), &chapter_id)
                        .ok()
                        .filter(|_| has_configured_model(&cfg.embed.model));
                let _ = verify_and_import_items(db, llm_opt.as_ref(), &chapter_id, items).await?;
                return render_export_string(db, &chapter_id, format).await;
            }

            if !has_configured_model(&cfg.reasoning.model)
                || !has_configured_model(&cfg.critic.model)
            {
                let bundle = prepare_generate_bundle(
                    db,
                    &cfg.prompts_dir,
                    &chapter_id,
                    &bp,
                    count,
                    gen_opts,
                )
                .await?;
                return Ok(serde_json::to_string_pretty(&bundle)?);
            }

            let tracker = UsageTracker::new(max_cost);
            let llm = RouterLlmProvider::new(cfg.clone(), tracker, Some(db.clone()), &chapter_id)?;
            let _ =
                generate_and_verify_with_options(db, &llm, &cfg, &chapter_id, &bp, count, gen_opts)
                    .await?;
            render_export_string(db, &chapter_id, format).await
        }
        "qgen_run" => {
            let path = req_path(&args, "path")?;
            let pdf_opts = PdfExtractOptions {
                chapter: opt_str(&args, "chapter"),
                pages: opt_str(&args, "pages"),
            };
            let chapter_id = opt_str(&args, "chapter_id")
                .unwrap_or_else(|| derive_chapter_id_with_pdf_opts(&path, &pdf_opts));
            validate_chapter_id(&chapter_id)?;
            let bp = PathBuf::from(
                opt_str(&args, "blueprint").unwrap_or_else(|| "default_exam".to_string()),
            );
            let count = parse_count(&args)?;
            let max_cost = parse_max_cost(&args)?;
            let retry_rejected = args
                .get("retry_rejected")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
            let format = parse_format(opt_str(&args, "format").as_deref())?;
            let gen_opts = GenerateOptions {
                show_progress: false,
                retry_rejected,
                force,
            };

            let mut cfg = base_with_ov;
            cfg.max_cost_usd = max_cost;
            let has_fast = has_configured_model(&cfg.fast.model);
            let has_gen_llms = has_configured_model(&cfg.reasoning.model)
                && has_configured_model(&cfg.critic.model);

            if has_fast && has_gen_llms {
                let tracker = UsageTracker::new(max_cost);
                let llm =
                    RouterLlmProvider::new(cfg.clone(), tracker, Some(db.clone()), &chapter_id)?;
                if let Some(out_dir) = opt_str(&args, "out_dir") {
                    let out_path = PathBuf::from(out_dir);
                    validate_output_path(&out_path)?;
                    run_full_pipeline_with_pdf_options(
                        db,
                        &llm,
                        &cfg,
                        &path,
                        &chapter_id,
                        &bp,
                        count,
                        &out_path,
                        gen_opts,
                        &pdf_opts,
                    )
                    .await?;
                } else {
                    ingest_chapter_to_db_with_options(
                        db,
                        &path,
                        &chapter_id,
                        Some(&llm),
                        &pdf_opts,
                    )
                    .await?;
                    analyze_chapter_in_db(
                        db,
                        &llm,
                        &chapter_id,
                        &cfg.prompts_dir,
                        cfg.max_concurrency,
                    )
                    .await?;
                    generate_and_verify_with_options(
                        db,
                        &llm,
                        &cfg,
                        &chapter_id,
                        &bp,
                        count,
                        gen_opts,
                    )
                    .await?;
                }
                return render_export_string(db, &chapter_id, format).await;
            }

            // Offline / host-agent progression when external LLM tiers are not configured.
            let ocr_llm = RouterLlmProvider::new(
                cfg.clone(),
                UsageTracker::new(max_cost),
                Some(db.clone()),
                &chapter_id,
            )
            .ok()
            .filter(|_| has_fast);
            ingest_chapter_to_db_with_options(
                db,
                &path,
                &chapter_id,
                ocr_llm.as_ref().map(|p| p as &dyn VisionOcr),
                &pdf_opts,
            )
            .await?;

            if let Some(pack) = opt_typed_arg::<ConceptPack>(&args, "concept_pack")? {
                import_concept_pack_in_db(db, &chapter_id, pack).await?;
            } else if db.get_concept_pack(&chapter_id).await?.is_none() {
                if has_fast {
                    let llm = RouterLlmProvider::new(
                        cfg.clone(),
                        UsageTracker::new(max_cost),
                        Some(db.clone()),
                        &chapter_id,
                    )?;
                    analyze_chapter_in_db(
                        db,
                        &llm,
                        &chapter_id,
                        &cfg.prompts_dir,
                        cfg.max_concurrency,
                    )
                    .await?;
                } else {
                    let bundle = prepare_analyze_bundle(db, &chapter_id, &cfg.prompts_dir).await?;
                    return Ok(serde_json::to_string_pretty(&bundle)?);
                }
            }

            if let Some(items) = opt_typed_arg::<Vec<McqItem>>(&args, "questions")? {
                let llm_opt = RouterLlmProvider::new(
                    cfg.clone(),
                    UsageTracker::new(max_cost),
                    Some(db.clone()),
                    &chapter_id,
                )
                .ok()
                .filter(|_| has_configured_model(&cfg.embed.model));
                let _ = verify_and_import_items(db, llm_opt.as_ref(), &chapter_id, items).await?;
                if let Some(out_dir) = opt_str(&args, "out_dir") {
                    export_all_formats(db, &chapter_id, &PathBuf::from(out_dir)).await?;
                }
                return render_export_string(db, &chapter_id, format).await;
            }

            let bundle =
                prepare_generate_bundle(db, &cfg.prompts_dir, &chapter_id, &bp, count, gen_opts)
                    .await?;
            Ok(serde_json::to_string_pretty(&bundle)?)
        }
        "qgen_list" => {
            let summaries = db.list_chapter_summaries().await?;
            Ok(serde_json::to_string_pretty(&summaries)?)
        }
        "qgen_export" => {
            let chapter_id = req_str(&args, "chapter_id")?;
            validate_chapter_id(&chapter_id)?;
            let format = parse_format(opt_str(&args, "format").as_deref())?;
            let course_code = opt_str(&args, "course_code");
            let topic = opt_str(&args, "topic");
            let exam_type = opt_str(&args, "exam_type");
            let difficulty = opt_str(&args, "difficulty");
            let agririse_opts = AgririseExportOptions {
                course_code: course_code.as_deref(),
                topic: topic.as_deref(),
                exam_type: exam_type.as_deref(),
                difficulty: difficulty.as_deref(),
            };
            if let Some(out_path) = opt_str(&args, "out_path") {
                let p = PathBuf::from(&out_path);
                validate_output_path(&p)?;
                export_chapter_with_options(db, &chapter_id, format, &p, &agririse_opts).await?;
            }
            render_export_string_with_options(db, &chapter_id, format, &agririse_opts).await
        }
        other => Err(QgenError::NotFound(format!("Unknown MCP tool '{other}'"))),
    }
}

async fn render_export_string(db: &Db, chapter_id: &str, format: ExportFormat) -> Result<String> {
    render_export_string_with_options(db, chapter_id, format, &AgririseExportOptions::default())
        .await
}

async fn render_export_string_with_options(
    db: &Db,
    chapter_id: &str,
    format: ExportFormat,
    agririse_opts: &AgririseExportOptions<'_>,
) -> Result<String> {
    let accepted = db.list_questions(chapter_id, true).await?;
    let telemetry = db.get_chapter_telemetry(chapter_id).await?;
    if accepted.is_empty() && telemetry.total_attempted == 0 {
        return Err(QgenError::NotFound(format!(
            "No generated questions or telemetry found for chapter_id '{chapter_id}'"
        )));
    }
    match format {
        ExportFormat::Json => json_exp::render_json(chapter_id, &accepted, &telemetry),
        ExportFormat::QaJson => qa::render_qa_json(chapter_id, &accepted, &telemetry),
        ExportFormat::Qa => Ok(qa::render_qa_text(&accepted)),
        ExportFormat::Markdown => Ok(markdown::render_markdown(chapter_id, &accepted, &telemetry)),
        ExportFormat::Csv => Ok(csv::render_csv(&accepted)),
        ExportFormat::Agririse => {
            let pack = db.get_concept_pack(chapter_id).await?;
            agririse::render_agririse_json(chapter_id, &accepted, pack.as_ref(), agririse_opts)
        }
    }
}

fn parse_format(raw: Option<&str>) -> Result<ExportFormat> {
    match raw
        .unwrap_or("qa-json")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "json" => Ok(ExportFormat::Json),
        "qa-json" | "qa_json" => Ok(ExportFormat::QaJson),
        "qa" => Ok(ExportFormat::Qa),
        "markdown" | "md" => Ok(ExportFormat::Markdown),
        "csv" => Ok(ExportFormat::Csv),
        "agririse" => Ok(ExportFormat::Agririse),
        other => Err(QgenError::Config(format!(
            "Unknown export format '{other}' (expected qa-json, qa, json, markdown, csv, agririse)"
        ))),
    }
}

fn req_str(args: &Value, key: &str) -> Result<String> {
    opt_str(args, key)
        .ok_or_else(|| QgenError::Config(format!("Missing required argument '{key}'")))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn req_path(args: &Value, key: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(req_str(args, key)?))
}

fn has_configured_model(model: &str) -> bool {
    let t = model.trim();
    !t.is_empty() && t != "offline"
}

fn opt_typed_arg<T: serde::de::DeserializeOwned>(args: &Value, key: &str) -> Result<Option<T>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Ok(None)
            } else {
                serde_json::from_str::<T>(s).map(Some).map_err(|e| {
                    QgenError::SchemaValidation(format!("Invalid JSON in '{key}': {e}"))
                })
            }
        }
        Some(v) => serde_json::from_value::<T>(v.clone())
            .map(Some)
            .map_err(|e| QgenError::SchemaValidation(format!("Invalid '{key}' payload: {e}"))),
    }
}

fn parse_count(args: &Value) -> Result<usize> {
    let raw = match args.get("count") {
        None | Some(Value::Null) => 30,
        Some(v) => v
            .as_u64()
            .ok_or_else(|| QgenError::Config("'count' must be a positive integer".to_string()))?,
    };
    let count = usize::try_from(raw).unwrap_or(usize::MAX);
    if count == 0 || count > MAX_QUESTIONS_PER_RUN {
        return Err(QgenError::Config(format!(
            "'count' ({count}) must be between 1 and {MAX_QUESTIONS_PER_RUN}"
        )));
    }
    Ok(count)
}

fn parse_max_cost(args: &Value) -> Result<Option<f64>> {
    match args.get("max_cost_usd") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let cost = v.as_f64().ok_or_else(|| {
                QgenError::Config("'max_cost_usd' must be a finite non-negative number".to_string())
            })?;
            validate_max_cost(Some(cost))
        }
    }
}

fn extract_overrides(args: &Value) -> RuntimeOverrides {
    RuntimeOverrides {
        provider: opt_str(args, "provider"),
        base_url: opt_str(args, "base_url"),
        api_key: opt_str(args, "api_key"),
        model: opt_str(args, "model"),
        embed_model: opt_str(args, "embed_model"),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "qgen_ingest",
            "description": "Parse a PDF, Markdown, or TXT chapter (with optional PDF chapter/page filter) into normalized sections, tables, and formulas and persist to SQLite.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to chapter file (.md, .txt, .pdf)" },
                    "chapter_id": { "type": "string", "description": "Optional identifier (defaults to file stem + chapter/page scope)" },
                    "chapter": { "type": "string", "description": "Optional PDF chapter number or title resolved from PDF outline/TOC (e.g. '11')" },
                    "pages": { "type": "string", "description": "Optional 1-based PDF page range (e.g. '274-301' or '1-5,8')" },
                    "provider": { "type": "string", "description": "Optional Vision OCR provider override (openai_compat | gemini)" },
                    "base_url": { "type": "string" },
                    "api_key": { "type": "string" },
                    "model": { "type": "string" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "qgen_analyze",
            "description": "Extract or import ConceptPack graph for an ingested chapter. If no external LLM key is configured, returns chapter windows + prompt + schema for the host agent to extract ConceptPack.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "chapter_id": { "type": "string", "description": "Chapter ID previously ingested" },
                    "concept_pack": { "type": "object", "description": "Optional pre-extracted ConceptPack JSON from the host agent" },
                    "provider": { "type": "string", "description": "Optional provider (openai_compat | gemini)" },
                    "base_url": { "type": "string" },
                    "api_key": { "type": "string" },
                    "model": { "type": "string" }
                },
                "required": ["chapter_id"]
            }
        },
        {
            "name": "qgen_generate",
            "description": "Plan blueprint slots, generate typed MCQs, run QA (or verify host-agent submitted `questions` via Rhai math + deterministic critic + dedup), and return compact Q/A JSON.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "chapter_id": { "type": "string" },
                    "blueprint": { "type": "string", "description": "Preset ('default_exam' or 'stem_rigorous') or TOML file path" },
                    "count": { "type": "integer", "minimum": 1 },
                    "questions": { "type": "array", "description": "Optional array of McqItem objects generated by the host agent for verification & export" },
                    "format": { "type": "string", "enum": ["qa-json", "qa", "json", "markdown", "csv", "agririse"] },
                    "max_cost_usd": { "type": "number" },
                    "retry_rejected": { "type": "boolean" },
                    "force": { "type": "boolean" },
                    "provider": { "type": "string" },
                    "base_url": { "type": "string" },
                    "api_key": { "type": "string" },
                    "model": { "type": "string" },
                    "embed_model": { "type": "string" }
                },
                "required": ["chapter_id"]
            }
        },
        {
            "name": "qgen_run",
            "description": "Run the end-to-end MCQ pipeline (supports PDF chapter/pages filtering and automatic host-agent stage bundles when no external API key is configured).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to chapter file (.md, .txt, .pdf)" },
                    "chapter_id": { "type": "string" },
                    "chapter": { "type": "string", "description": "Optional PDF chapter number or title resolved from outline/TOC" },
                    "pages": { "type": "string", "description": "Optional 1-based PDF page range (e.g. '274-301')" },
                    "blueprint": { "type": "string", "description": "Preset ('default_exam' or 'stem_rigorous') or TOML path" },
                    "count": { "type": "integer", "minimum": 1 },
                    "concept_pack": { "type": "object", "description": "Optional host-agent ConceptPack JSON" },
                    "questions": { "type": "array", "description": "Optional host-agent McqItem array to verify & export" },
                    "max_cost_usd": { "type": "number" },
                    "retry_rejected": { "type": "boolean" },
                    "force": { "type": "boolean" },
                    "out_dir": { "type": "string", "description": "Optional directory to write questions.json, qa_questions.json, exam.md, anki.csv, agririse_questions.json" },
                    "format": { "type": "string", "enum": ["qa-json", "qa", "json", "markdown", "csv", "agririse"] },
                    "provider": { "type": "string" },
                    "base_url": { "type": "string" },
                    "api_key": { "type": "string" },
                    "model": { "type": "string" },
                    "embed_model": { "type": "string" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "qgen_export",
            "description": "Export accepted questions for a chapter in qa-json (compact Q1/A-D/Answer JSON), qa, json, markdown, csv, or agririse (AgriRise bulk upload JSON array).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "chapter_id": { "type": "string" },
                    "format": { "type": "string", "enum": ["qa-json", "qa", "json", "markdown", "csv", "agririse"] },
                    "out_path": { "type": "string", "description": "Optional file path to also write the export on disk" },
                    "course_code": { "type": "string", "description": "Optional courseCode for format=agririse (e.g. 'APB 211')" },
                    "topic": { "type": "string", "description": "Optional topic for format=agririse" },
                    "exam_type": { "type": "string", "description": "Optional examType for format=agririse (defaults to 'Practice')" },
                    "difficulty": { "type": "string", "description": "Optional difficulty override for format=agririse ('Easy', 'Medium', 'Hard')" }
                },
                "required": ["chapter_id"]
            }
        },
        {
            "name": "qgen_list",
            "description": "List all chapters, ConceptPack availability, accepted/attempted question counts, and USD spend in SQLite.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::schemas::audit::{AuditReport, AuditStatus};
    use crate::schemas::blueprint::{BloomLevel, Difficulty};
    use crate::schemas::question::{McqItem, OptionItem, QuestionPayload, QuestionType};

    #[tokio::test]
    async fn mcp_initialize_list_ingest_and_export_qa_json_work() {
        let db = Db::open_in_memory().await.unwrap();
        let cfg = AppConfig::offline(PathBuf::from(":memory:"));

        let init_resp = handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            &cfg,
            &db,
        )
        .await
        .unwrap();
        assert_eq!(init_resp["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "qgen-rs");

        // Notification yields no response.
        assert!(handle_mcp_line(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            &cfg,
            &db,
        )
        .await
        .is_none());

        let list_resp = handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            &cfg,
            &db,
        )
        .await
        .unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 6);

        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_chapter.md");
        let ingest_req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "qgen_ingest",
                "arguments": { "path": fixture, "chapter_id": "mcp_ch" }
            }
        })
        .to_string();
        let ingest_resp = handle_mcp_line(&ingest_req, &cfg, &db).await.unwrap();
        assert_eq!(ingest_resp["result"]["isError"], false);

        // Save one accepted item and query qgen_export in default qa-json format.
        let item = McqItem {
            id: Uuid::new_v4(),
            chapter_id: "mcp_ch".into(),
            question_type: QuestionType::ConceptualCase,
            bloom_level: BloomLevel::Apply,
            difficulty: Difficulty::Medium,
            tested_concept_ids: vec!["C01".into()],
            stem: "Alcohol Dehydrogenase activity low in roots of?".into(),
            payload: QuestionPayload::ConceptualCase { scenario: None },
            options: [
                OptionItem {
                    label: 'A',
                    text: "Maize".into(),
                    is_correct: true,
                    distractor_misconception: None,
                },
                OptionItem {
                    label: 'B',
                    text: "Rice".into(),
                    is_correct: false,
                    distractor_misconception: Some("M1".into()),
                },
                OptionItem {
                    label: 'C',
                    text: "Sugarcane".into(),
                    is_correct: false,
                    distractor_misconception: Some("M2".into()),
                },
                OptionItem {
                    label: 'D',
                    text: "Barley".into(),
                    is_correct: false,
                    distractor_misconception: Some("M3".into()),
                },
            ],
            correct_label: 'A',
            detailed_explanation: "Derivation".into(),
        };
        let audit = AuditReport {
            math_check: None,
            blind_solve: None,
            critic_score: None,
            refinement_attempts: 0,
            final_status: AuditStatus::Accepted,
        };
        db.save_question_and_audit(&item, &audit, None, None)
            .await
            .unwrap();

        let export_req = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "qgen_export",
                "arguments": { "chapter_id": "mcp_ch", "format": "qa-json" }
            }
        })
        .to_string();
        let export_resp = handle_mcp_line(&export_req, &cfg, &db).await.unwrap();
        assert_eq!(export_resp["result"]["isError"], false);
        let text = export_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["questions"][0]["answer"], "A");
        assert!(parsed["questions"][0]["formatted"]
            .as_str()
            .unwrap()
            .contains("Q1. Alcohol Dehydrogenase activity low in roots of?\nA) Maize"));

        let agririse_req = json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/call",
            "params": {
                "name": "qgen_export",
                "arguments": {
                    "chapter_id": "mcp_ch",
                    "format": "agririse",
                    "course_code": "APB 211",
                    "topic": "Central Dogma"
                }
            }
        })
        .to_string();
        let agririse_resp = handle_mcp_line(&agririse_req, &cfg, &db).await.unwrap();
        assert_eq!(agririse_resp["result"]["isError"], false);
        let agririse_arr: Value = serde_json::from_str(
            agririse_resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(agririse_arr[0]["courseCode"], "APB 211");
        assert_eq!(agririse_arr[0]["topic"], "Central Dogma");
        assert_eq!(agririse_arr[0]["correctIndex"], 0);

        let list_chapters_req = json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "qgen_list", "arguments": {} }
        })
        .to_string();
        let list_ch_resp = handle_mcp_line(&list_chapters_req, &cfg, &db)
            .await
            .unwrap();
        assert_eq!(list_ch_resp["result"]["isError"], false);
        let list_txt = list_ch_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(list_txt.contains("mcp_ch"));

        // Reject oversized JSON-RPC line cleanly.
        let mut big = vec![b'a'; 128];
        big.push(b'\n');
        let mut cursor = std::io::Cursor::new(big);
        let err = read_bounded_line(&mut cursor, 64).await.unwrap_err();
        assert!(err.to_string().contains("exceeded maximum length"));

        // Reject excessive count or '..' path traversal in MCP arguments.
        let bad_count = json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "qgen_generate",
                "arguments": { "chapter_id": "mcp_ch", "count": 999999 }
            }
        })
        .to_string();
        let bad_count_resp = handle_mcp_line(&bad_count, &cfg, &db).await.unwrap();
        assert_eq!(bad_count_resp["result"]["isError"], true);

        let bad_out = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "qgen_export",
                "arguments": { "chapter_id": "mcp_ch", "out_path": "../escape.json" }
            }
        })
        .to_string();
        let bad_out_resp = handle_mcp_line(&bad_out, &cfg, &db).await.unwrap();
        assert_eq!(bad_out_resp["result"]["isError"], true);
    }

    #[tokio::test]
    async fn mcp_host_agent_offline_workflow_enforces_math_critic_and_dedup() {
        let db = Db::open_in_memory().await.unwrap();
        let cfg = AppConfig::offline(PathBuf::from(":memory:"));
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_chapter.md");

        // 1. qgen_run without external API key ingests & returns analyze bundle.
        let run1 = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "qgen_run",
                "arguments": { "path": fixture, "chapter_id": "agent_ch", "count": 4 }
            }
        })
        .to_string();
        let r1 = handle_mcp_line(&run1, &cfg, &db).await.unwrap();
        assert_eq!(r1["result"]["isError"], false);
        let b1: Value =
            serde_json::from_str(r1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(b1["mode"], "agent_action_required");
        assert_eq!(b1["stage"], "analyze");
        assert!(!b1["windows"].as_array().unwrap().is_empty());

        // 2. Import ConceptPack via qgen_analyze
        let analyze_req = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "qgen_analyze",
                "arguments": {
                    "chapter_id": "agent_ch",
                    "concept_pack": {
                        "chapter_id": "agent_ch",
                        "chapter_title": "Thermo",
                        "source_hash": "ignored",
                        "concepts": [{
                            "id": "C01",
                            "title": "First Law",
                            "section_ref": "S02",
                            "core_explanation": "dU = q + w",
                            "edge_cases_and_exceptions": ["Free expansion"],
                            "common_misconceptions": ["Sign of work"],
                            "prerequisite_ids": [],
                            "related_ids": []
                        }],
                        "formulas": [],
                        "causal_links": [],
                        "data_tables": []
                    }
                }
            }
        })
        .to_string();
        let r2 = handle_mcp_line(&analyze_req, &cfg, &db).await.unwrap();
        assert_eq!(r2["result"]["isError"], false);

        // 3. Call qgen_generate without questions -> returns slot plan bundle
        let gen_plan_req = json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "qgen_generate",
                "arguments": { "chapter_id": "agent_ch", "count": 3 }
            }
        })
        .to_string();
        let r3 = handle_mcp_line(&gen_plan_req, &cfg, &db).await.unwrap();
        assert_eq!(r3["result"]["isError"], false);
        let b3: Value =
            serde_json::from_str(r3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(b3["stage"], "generate");
        assert_eq!(b3["pending_slots"].as_array().unwrap().len(), 3);

        // 4. Submit 4 items: 1 valid numerical, 1 bad math (rejected), 1 crutch (rejected), 1 lexical duplicate (rejected)
        let good_item = json!({
            "id": Uuid::new_v4(),
            "chapter_id": "agent_ch",
            "question_type": "Numerical",
            "bloom_level": "Apply",
            "difficulty": "Medium",
            "tested_concept_ids": ["C01"],
            "stem": "A gas absorbs 200 J heat and does 50 J work. Calculate ΔU.",
            "payload": {
                "kind": "numerical",
                "given_data": ["q = +200 J", "w = -50 J"],
                "rhai_verification_script": "#{ answer: 150.0, distractors: [250.0, -150.0, 50.0] }",
                "expected_unit": "J"
            },
            "options": [
                {"label": "A", "text": "150 J", "is_correct": true, "distractor_misconception": null},
                {"label": "B", "text": "250 J", "is_correct": false, "distractor_misconception": "M1"},
                {"label": "C", "text": "-150 J", "is_correct": false, "distractor_misconception": "M2"},
                {"label": "D", "text": "50 J", "is_correct": false, "distractor_misconception": "M3"}
            ],
            "correct_label": "A",
            "detailed_explanation": "dU = 200 - 50 = 150 J"
        });
        let dup_item = json!({
            "id": Uuid::new_v4(),
            "chapter_id": "agent_ch",
            "question_type": "Numerical",
            "bloom_level": "Apply",
            "difficulty": "Medium",
            "tested_concept_ids": ["C01"],
            "stem": "A gas absorbs 200 J heat and does 50 J work. Calculate ΔU.",
            "payload": {
                "kind": "numerical",
                "given_data": ["q = +200 J", "w = -50 J"],
                "rhai_verification_script": "#{ answer: 150.0, distractors: [250.0, -150.0, 50.0] }",
                "expected_unit": "J"
            },
            "options": [
                {"label": "A", "text": "150 J", "is_correct": true, "distractor_misconception": null},
                {"label": "B", "text": "250 J", "is_correct": false, "distractor_misconception": "M1"},
                {"label": "C", "text": "-150 J", "is_correct": false, "distractor_misconception": "M2"},
                {"label": "D", "text": "50 J", "is_correct": false, "distractor_misconception": "M3"}
            ],
            "correct_label": "A",
            "detailed_explanation": "Duplicate of first numerical question."
        });
        let bad_math = json!({
            "id": Uuid::new_v4(),
            "chapter_id": "agent_ch",
            "question_type": "Numerical",
            "bloom_level": "Apply",
            "difficulty": "Medium",
            "tested_concept_ids": ["C01"],
            "stem": "Another numerical problem?",
            "payload": {
                "kind": "numerical",
                "given_data": ["q = 100 J"],
                "rhai_verification_script": "#{ answer: 999.0, distractors: [10.0, 20.0, 30.0] }",
                "expected_unit": "J"
            },
            "options": [
                {"label": "A", "text": "100 J", "is_correct": true, "distractor_misconception": null},
                {"label": "B", "text": "10 J", "is_correct": false, "distractor_misconception": "M1"},
                {"label": "C", "text": "20 J", "is_correct": false, "distractor_misconception": "M2"},
                {"label": "D", "text": "30 J", "is_correct": false, "distractor_misconception": "M3"}
            ],
            "correct_label": "A",
            "detailed_explanation": "Broken"
        });
        let crutch = json!({
            "id": Uuid::new_v4(),
            "chapter_id": "agent_ch",
            "question_type": "ConceptualCase",
            "bloom_level": "Apply",
            "difficulty": "Medium",
            "tested_concept_ids": ["C01"],
            "stem": "According to the chapter, why does expansion occur?",
            "payload": {"kind": "conceptual_case", "scenario": null},
            "options": [
                {"label": "A", "text": "All of the above", "is_correct": true, "distractor_misconception": null},
                {"label": "B", "text": "Reason 1", "is_correct": false, "distractor_misconception": "M1"},
                {"label": "C", "text": "Reason 2", "is_correct": false, "distractor_misconception": "M2"},
                {"label": "D", "text": "Reason 3", "is_correct": false, "distractor_misconception": "M3"}
            ],
            "correct_label": "A",
            "detailed_explanation": "Should be hard-rejected"
        });

        let submit_req = json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "qgen_generate",
                "arguments": {
                    "chapter_id": "agent_ch",
                    "questions": [good_item, bad_math, crutch, dup_item]
                }
            }
        })
        .to_string();
        let r4 = handle_mcp_line(&submit_req, &cfg, &db).await.unwrap();
        assert_eq!(r4["result"]["isError"], false, "unexpected error: {:?}", r4);
        let export: Value =
            serde_json::from_str(r4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(export["questions"].as_array().unwrap().len(), 1);
        assert_eq!(export["telemetry"]["rejected_math"], 1);
        assert_eq!(export["telemetry"]["rejected_critic"], 1);
        assert_eq!(export["telemetry"]["rejected_duplicate"], 1);
    }
}
