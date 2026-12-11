#![forbid(unsafe_code)]

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use qgen_rs::config::{AppConfig, RuntimeOverrides};
use qgen_rs::export::agririse::AgririseExportOptions;
use qgen_rs::export::{export_chapter_with_options, ExportFormat};
use qgen_rs::ingestion::PdfExtractOptions;
use qgen_rs::llm::tracker::UsageTracker;
use qgen_rs::llm::RouterLlmProvider;
use qgen_rs::mcp::run_stdio_server;
use qgen_rs::pipeline::{
    analyze_chapter_in_db, derive_chapter_id_with_pdf_opts, generate_and_verify_with_options,
    import_concept_pack_in_db, ingest_chapter_to_db_with_options, prepare_analyze_bundle,
    prepare_generate_bundle, run_full_pipeline_with_pdf_options, verify_and_import_items,
    GenerateOptions,
};
use qgen_rs::schemas::audit::TelemetrySummary;
use qgen_rs::schemas::knowledge::ConceptPack;
use qgen_rs::schemas::question::McqItem;
use qgen_rs::security::{read_bounded_bytes, MAX_CHAPTER_BYTES};
use qgen_rs::storage::Db;

#[derive(Parser)]
#[command(
    name = "qgen",
    version,
    about = "High-rigor chapter-wise AI MCQ engine with 4-gate adversarial QA"
)]
struct Cli {
    /// Override SQLite database path (defaults to QGEN_DB_PATH or qgen.db)
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    /// Load environment variables from a specific .env file
    #[arg(long, global = true)]
    env_file: Option<PathBuf>,

    /// Override LLM provider (openai_compat | gemini)
    #[arg(long, global = true)]
    provider: Option<String>,

    /// Override API base URL (e.g. https://openrouter.ai/api/v1 or http://localhost:11434/v1)
    #[arg(long, global = true)]
    base_url: Option<String>,

    /// Override API key
    #[arg(long, global = true)]
    api_key: Option<String>,

    /// Override model name for Fast, Reasoning, and Critic tiers
    #[arg(long, global = true)]
    model: Option<String>,

    /// Override embedding model name for Gate 4 semantic deduplication
    #[arg(long, global = true)]
    embed_model: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Parse PDF/Markdown/TXT into normalized sections, tables, and formulas; save to SQLite.
    Ingest {
        path: PathBuf,
        #[arg(long)]
        chapter_id: Option<String>,
        /// Target PDF chapter name or number resolved from PDF outline/TOC (e.g. '11' or 'Transcription')
        #[arg(long)]
        chapter: Option<String>,
        /// Explicit 1-based PDF page range (e.g. '274-301' or '1-5,8')
        #[arg(long)]
        pages: Option<String>,
    },
    /// Extract multi-pass ConceptPack graph from an ingested chapter and cache in SQLite.
    Analyze {
        #[arg(long)]
        chapter_id: String,
        /// Output chapter windows and ConceptPack prompt/schema JSON for host-agent extraction (no LLM key needed)
        #[arg(long)]
        prepare: bool,
        /// Validate and save a pre-extracted ConceptPack JSON file into SQLite
        #[arg(long)]
        import_concepts: Option<PathBuf>,
    },
    /// Plan blueprint slots, generate typed MCQs, and run 4-gate QA (resumable).
    Generate {
        #[arg(long)]
        chapter_id: String,
        #[arg(long, default_value = "default_exam")]
        blueprint: PathBuf,
        #[arg(long, default_value_t = 30)]
        count: usize,
        #[arg(long)]
        max_cost_usd: Option<f64>,
        /// Re-run slots whose previous QA result was rejected (keeps Accepted questions)
        #[arg(long)]
        retry_rejected: bool,
        /// Clear all slot checkpoints for this run and regenerate from scratch
        #[arg(long)]
        force: bool,
        /// Output blueprint slots and generation prompt templates JSON for host-agent generation (no LLM key needed)
        #[arg(long)]
        prepare: bool,
        /// Validate, run Rhai/critic/dedup QA, and import pre-generated McqItem JSON array into SQLite
        #[arg(long)]
        import_questions: Option<PathBuf>,
    },
    /// End-to-end pipeline: ingest -> analyze -> generate -> export (JSON, QA-JSON, Markdown, CSV).
    Run {
        path: PathBuf,
        #[arg(long)]
        chapter_id: Option<String>,
        /// Target PDF chapter name or number resolved from PDF outline/TOC (e.g. '11')
        #[arg(long)]
        chapter: Option<String>,
        /// Explicit 1-based PDF page range (e.g. '274-301' or '1-5,8')
        #[arg(long)]
        pages: Option<String>,
        #[arg(long, default_value = "default_exam")]
        blueprint: PathBuf,
        #[arg(long, default_value_t = 30)]
        count: usize,
        #[arg(long, default_value = "./output")]
        out: PathBuf,
        #[arg(long)]
        max_cost_usd: Option<f64>,
        /// Re-run slots whose previous QA result was rejected
        #[arg(long)]
        retry_rejected: bool,
        /// Clear all slot checkpoints for this run and regenerate from scratch
        #[arg(long)]
        force: bool,
    },
    /// Export accepted questions and telemetry summary from SQLite.
    Export {
        #[arg(long)]
        chapter_id: String,
        #[arg(long, value_enum, default_value_t = ExportFormat::QaJson)]
        format: ExportFormat,
        #[arg(long)]
        out: PathBuf,
        /// Optional course code metadata (used by `--format agririse`, e.g. 'APB 211')
        #[arg(long)]
        course_code: Option<String>,
        /// Optional topic metadata (used by `--format agririse`)
        #[arg(long)]
        topic: Option<String>,
        /// Optional exam type metadata (used by `--format agririse`, defaults to 'Practice')
        #[arg(long)]
        exam_type: Option<String>,
        /// Optional difficulty override (used by `--format agririse`, e.g. 'Easy', 'Medium', 'Hard')
        #[arg(long)]
        difficulty: Option<String>,
    },
    /// List stored chapters, ConceptPack status, question counts, and spend in SQLite.
    List,
    /// Start a stdio MCP server exposing qgen tools over JSON-RPC 2.0.
    Mcp,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Log strictly to stderr so `qgen mcp` keeps stdout clean for JSON-RPC frames.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let mut config = AppConfig::from_env_file(cli.env_file.as_deref())?;
    if let Some(db_override) = cli.db {
        qgen_rs::security::validate_output_path(&db_override)?;
        config.db_path = db_override;
    }
    config.apply_overrides(&RuntimeOverrides {
        provider: cli.provider,
        base_url: cli.base_url,
        api_key: cli.api_key,
        model: cli.model,
        embed_model: cli.embed_model,
    })?;
    let db = Db::open(&config.db_path).await?;

    match cli.command {
        Commands::Ingest {
            path,
            chapter_id,
            chapter,
            pages,
        } => {
            let pdf_opts = PdfExtractOptions { pages, chapter };
            let cid =
                chapter_id.unwrap_or_else(|| derive_chapter_id_with_pdf_opts(&path, &pdf_opts));
            let tracker = UsageTracker::new(None);
            let ocr_llm = RouterLlmProvider::new(config.clone(), tracker, Some(db.clone()), &cid)
                .ok()
                .filter(|_| !config.fast.model.is_empty());
            let doc = ingest_chapter_to_db_with_options(
                &db,
                &path,
                &cid,
                ocr_llm.as_ref().map(|p| p as &dyn qgen_rs::llm::VisionOcr),
                &pdf_opts,
            )
            .await?;
            println!(
                "Ingested '{}' — \"{}\" ({} sections, {} tables, {} formulas)",
                doc.chapter_id,
                doc.title,
                doc.sections.len(),
                doc.tables.len(),
                doc.formulas.len()
            );
        }
        Commands::Analyze {
            chapter_id,
            prepare,
            import_concepts,
        } => {
            if prepare {
                let bundle = prepare_analyze_bundle(&db, &chapter_id, &config.prompts_dir).await?;
                println!("{}", serde_json::to_string_pretty(&bundle)?);
            } else if let Some(pack_path) = import_concepts {
                let raw = read_bounded_bytes(&pack_path, MAX_CHAPTER_BYTES)?;
                let pack: ConceptPack = serde_json::from_slice(&raw)?;
                let saved = import_concept_pack_in_db(&db, &chapter_id, pack).await?;
                println!(
                    "Imported ConceptPack '{}' -> {} concepts, {} formulas, {} causal links, {} tables",
                    saved.chapter_id,
                    saved.concepts.len(),
                    saved.formulas.len(),
                    saved.causal_links.len(),
                    saved.data_tables.len()
                );
            } else {
                let tracker = UsageTracker::new(None);
                let llm =
                    RouterLlmProvider::new(config.clone(), tracker, Some(db.clone()), &chapter_id)?;
                let pack = analyze_chapter_in_db(
                    &db,
                    &llm,
                    &chapter_id,
                    &config.prompts_dir,
                    config.max_concurrency,
                )
                .await?;
                println!(
                    "Analyzed '{}' -> {} concepts, {} formulas, {} causal links, {} tables",
                    pack.chapter_id,
                    pack.concepts.len(),
                    pack.formulas.len(),
                    pack.causal_links.len(),
                    pack.data_tables.len()
                );
            }
        }
        Commands::Generate {
            chapter_id,
            blueprint,
            count,
            max_cost_usd,
            retry_rejected,
            force,
            prepare,
            import_questions,
        } => {
            let gen_opts = GenerateOptions {
                show_progress: true,
                retry_rejected,
                force,
            };
            if prepare {
                let bundle = prepare_generate_bundle(
                    &db,
                    &config.prompts_dir,
                    &chapter_id,
                    &blueprint,
                    count,
                    gen_opts,
                )
                .await?;
                println!("{}", serde_json::to_string_pretty(&bundle)?);
            } else if let Some(q_path) = import_questions {
                let raw = read_bounded_bytes(&q_path, MAX_CHAPTER_BYTES)?;
                let items: Vec<McqItem> = serde_json::from_slice(&raw)?;
                let max_cost_usd = qgen_rs::security::validate_max_cost(max_cost_usd)?;
                config.max_cost_usd = max_cost_usd;
                let tracker = UsageTracker::new(max_cost_usd);
                let llm_opt =
                    RouterLlmProvider::new(config.clone(), tracker, Some(db.clone()), &chapter_id)
                        .ok()
                        .filter(|_| !config.embed.model.trim().is_empty());
                let tel =
                    verify_and_import_items(&db, llm_opt.as_ref(), &chapter_id, items).await?;
                print_telemetry(&chapter_id, &tel);
            } else {
                let max_cost_usd = qgen_rs::security::validate_max_cost(max_cost_usd)?;
                config.max_cost_usd = max_cost_usd;
                let tracker = UsageTracker::new(max_cost_usd);
                let llm =
                    RouterLlmProvider::new(config.clone(), tracker, Some(db.clone()), &chapter_id)?;
                let tel = generate_and_verify_with_options(
                    &db,
                    &llm,
                    &config,
                    &chapter_id,
                    &blueprint,
                    count,
                    gen_opts,
                )
                .await?;
                print_telemetry(&chapter_id, &tel);
            }
        }
        Commands::Run {
            path,
            chapter_id,
            chapter,
            pages,
            blueprint,
            count,
            out,
            max_cost_usd,
            retry_rejected,
            force,
        } => {
            let max_cost_usd = qgen_rs::security::validate_max_cost(max_cost_usd)?;
            config.max_cost_usd = max_cost_usd;
            let pdf_opts = PdfExtractOptions { pages, chapter };
            let cid =
                chapter_id.unwrap_or_else(|| derive_chapter_id_with_pdf_opts(&path, &pdf_opts));
            let tracker = UsageTracker::new(max_cost_usd);
            let llm = RouterLlmProvider::new(config.clone(), tracker, Some(db.clone()), &cid)?;
            let tel = run_full_pipeline_with_pdf_options(
                &db,
                &llm,
                &config,
                &path,
                &cid,
                &blueprint,
                count,
                &out,
                GenerateOptions {
                    show_progress: true,
                    retry_rejected,
                    force,
                },
                &pdf_opts,
            )
            .await?;
            print_telemetry(&cid, &tel);
            println!("Exported outputs to {}", out.display());
        }
        Commands::Export {
            chapter_id,
            format,
            out,
            course_code,
            topic,
            exam_type,
            difficulty,
        } => {
            let agririse_opts = AgririseExportOptions {
                course_code: course_code.as_deref(),
                topic: topic.as_deref(),
                exam_type: exam_type.as_deref(),
                difficulty: difficulty.as_deref(),
            };
            let tel =
                export_chapter_with_options(&db, &chapter_id, format, &out, &agririse_opts).await?;
            print_telemetry(&chapter_id, &tel);
            println!("Wrote export to {}", out.display());
        }
        Commands::List => {
            let rows = db.list_chapter_summaries().await?;
            if rows.is_empty() {
                println!("No chapters found in {}", config.db_path.display());
            } else {
                println!(
                    "{:<24} {:<8} {:<10} {:<10} TITLE",
                    "CHAPTER_ID", "PACK", "ACCEPTED", "COST_USD"
                );
                for r in rows {
                    println!(
                        "{:<24} {:<8} {}/{:<8} ${:<9.4} {}",
                        r.chapter_id,
                        if r.has_concept_pack { "yes" } else { "no" },
                        r.accepted_count,
                        r.attempted_count,
                        r.total_cost_usd,
                        r.title
                    );
                }
            }
        }
        Commands::Mcp => {
            run_stdio_server(config, db).await?;
        }
    }

    Ok(())
}

fn print_telemetry(chapter_id: &str, t: &TelemetrySummary) {
    println!(
        "\n[Telemetry: {chapter_id}] attempted={} accepted={} ({:.1}%) | rejected: math={}, blind_solve={}, critic={}, duplicate={} | cost=${:.4} ({})",
        t.total_attempted,
        t.accepted,
        t.acceptance_rate * 100.0,
        t.rejected_math,
        t.rejected_blind_solve,
        t.rejected_critic,
        t.rejected_duplicate,
        t.total_cost_usd,
        t.cost_per_accepted_usd
            .map(|c| format!("${c:.4}/accepted"))
            .unwrap_or_else(|| "n/a".to_string())
    );
}
