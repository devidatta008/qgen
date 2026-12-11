# Coding Agent Specification: `qgen-rs` — High-Rigor Chapter-Wise AI MCQ Engine (Rust)

## Role & Objective
You are an expert Rust systems and AI-pipeline engineer. Build a production-grade Rust repository named `qgen-rs` that ingests chapter-wise educational material (PDF, Markdown, plain text), builds a deep structured understanding of the chapter's concepts, and generates exam-grade multiple-choice questions across all major archetypes (**Numerical**, **Data/Table-Based**, **Assertion–Reason**, **Multi-Statement**, **Conceptual/Case-Study**, and **Match-the-Following**).

**Non-negotiable quality standard:** Never generate MCQs directly from raw text chunks in a single pass. Every question must pass through a multi-stage pipeline:
1. **Layout-Aware Chapter Ingestion** (preserving tables, LaTeX equations, and headings).
2. **Concept Graph & Knowledge Extraction** (understanding definitions, laws, formulas, units, edge cases, and cross-subtopic links).
3. **Exam Blueprint Planning** (allocating question types, Bloom's taxonomy levels, and difficulty distribution).
4. **Typed Structured Generation** (strict JSON-schema-enforced generation per question archetype).
5. **Adversarial 4-Gate QA Engine** (sandboxed Rhai math verification, independent Blind Solver, Psychometric Rubric Critic with 1-pass Refiner, and embedding-based semantic deduplication).

Execute this build **step-by-step in phases**. Do not move to the next phase until the current phase compiles cleanly (`cargo clippy --all-targets -- -D warnings`) and passes all unit/integration tests (`cargo test`).

## 1. Tech Stack & Cargo Dependencies
Use **Rust 2021 edition (MSRV 1.80+)** with a single Cargo package (`src/lib.rs` + `src/main.rs`) to avoid workspace boilerplate while maintaining strict module boundaries.

Include these exact crates in `Cargo.toml`:
- **Async & HTTP:** `tokio` (`full`), `reqwest` (`json`, `rustls-tls`, `multipart`), `futures`, `async-trait`
- **Data, Schemas & Config:** `serde` (`derive`), `serde_json`, `schemars` (auto-generate JSON schemas from Rust structs for LLM structured outputs), `toml`, `uuid` (`v4`, `serde`), `chrono` (`serde`), `sha2` (content hashing for cache invalidation)
- **Templating:** `minijinja` (Jinja2-compatible prompt templates loaded from `configs/prompts/`)
- **Document Ingestion:** `pdf-extract` (native PDF text), `regex`, `pulldown-cmark` (Markdown AST parsing to preserve headings, lists, and tables)
- **Sandboxed Math Verification:** `rhai` (embedded pure-Rust scripting engine with strict operation limits—executes generated numerical/data verification scripts safely with zero external subprocesses)
- **Persistence:** `rusqlite` (`bundled`) wrapped behind an async-safe repository layer (`tokio::task::spawn_blocking`) so builds never depend on system SQLite or compile-time `DATABASE_URL`
- **CLI & Telemetry:** `clap` (`derive`), `tracing`, `tracing-subscriber` (`env-filter`), `indicatif`, `dotenvy`, `thiserror`, `anyhow`

## 2. Repository Structure
Create the following exact directory layout:

```text
qgen-rs/
├── Cargo.toml
├── .env.example
├── README.md
├── configs/
│   ├── blueprints/
│   │   ├── default_exam.toml       # Balanced high-difficulty blueprint
│   │   └── stem_rigorous.toml      # Heavy numerical + data + assertion-reason mix
│   └── prompts/
│       ├── concept_extract.j2
│       ├── gen_numerical.j2
│       ├── gen_data_based.j2
│       ├── gen_assertion_reason.j2
│       ├── gen_statement_based.j2
│       ├── gen_conceptual.j2
│       ├── gen_match_following.j2
│       ├── qa_blind_solver.j2
│       ├── qa_rubric_critic.j2
│       └── qa_refiner.j2
├── src/
│   ├── main.rs                     # Clap CLI entrypoint
│   ├── lib.rs                      # Public library exports
│   ├── config.rs                   # Env + TOML config & model routing
│   ├── error.rs                    # Typed QgenError enum (thiserror)
│   ├── schemas/
│   │   ├── mod.rs
│   │   ├── document.rs             # ChapterDoc, Section, ExtractedTable, FormulaBlock
│   │   ├── knowledge.rs            # ConceptPack, ConceptNode, FormulaSpec, CausalLink
│   │   ├── blueprint.rs            # ExamBlueprint, QuestionSlot, BloomLevel, Difficulty
│   │   ├── question.rs             # QuestionType, McqItem, OptionItem, DistractorRationale
│   │   └── audit.rs                # MathCheckResult, BlindSolveResult, CriticScore, AuditReport
│   ├── llm/
│   │   ├── mod.rs                  # LlmProvider trait, ModelTier (Fast, Reasoning, Critic, Embed)
│   │   ├── openai_compat.rs        # OpenAI / OpenRouter / DeepSeek / local vLLM adapter
│   │   ├── gemini.rs               # Google Gemini generateContent + responseSchema adapter
│   │   ├── retry.rs                # Exponential backoff with jitter for 429/5xx
│   │   └── tracker.rs              # Thread-safe token usage & USD cost ledger
│   ├── storage/
│   │   ├── mod.rs                  # SQLite schema migrations & async wrapper
│   │   └── repo.rs                 # CRUD for chapters, concept packs, questions, audit logs, embeddings
│   ├── ingestion/
│   │   ├── mod.rs                  # DocumentExtractor trait + router by file extension
│   │   ├── markdown.rs             # pulldown-cmark parser preserving tables & LaTeX spans
│   │   ├── pdf.rs                  # pdf-extract + optional pdftoppm -> Vision LLM fallback
│   │   └── splitter.rs             # Chapter/subtopic normalizer & token-aware windowing
│   ├── knowledge/
│   │   ├── mod.rs
│   │   └── extractor.rs            # Multi-pass concept extraction + cross-subtopic graph merging
│   ├── blueprint/
│   │   ├── mod.rs
│   │   └── planner.rs              # Maps ConceptPack density -> exact QuestionSlot assignments
│   ├── generators/
│   │   ├── mod.rs                  # Dispatcher routing QuestionSlot -> typed generator
│   │   └── typed.rs                # Schema-enforced generation using minijinja + schemars
│   ├── verification/
│   │   ├── mod.rs                  # Orchestrates all 4 QA gates + 1-retry Refiner loop
│   │   ├── math_sandbox.rs         # Rhai engine with max_operations(10_000) & float tolerance
│   │   ├── blind_solver.rs         # Independent solve without answer key/explanation
│   │   ├── critic.rs               # 5-dimension psychometric scoring (threshold >= 8.5/10)
│   │   └── dedup.rs                # Cosine similarity filter (reject if >= 0.85)
│   ├── export/
│   │   ├── mod.rs
│   │   ├── json.rs                 # Full structured bank with audit metadata
│   │   ├── markdown.rs             # Clean printable exam paper + separate answer key
│   │   └── csv.rs                  # LMS/Anki-compatible flat export
│   └── pipeline.rs                 # End-to-end resumable orchestrator with checkpointing
└── tests/
    ├── fixtures/
    │   └── sample_chapter.md       # Rich physics/chemistry/biology test chapter with tables & formulas
    ├── math_sandbox_tests.rs
    ├── dedup_tests.rs
    └── pipeline_mock_tests.rs      # Full pipeline test using a deterministic MockLlmProvider
```

## 3. Core Data Models (`src/schemas/`)
Every LLM-facing struct must derive `Serialize`, `Deserialize`, `JsonSchema` (`schemars`), and `Debug`, `Clone`.

### 3.1 `ConceptPack` (`schemas/knowledge.rs`)
Before generating any question, the chapter is distilled into:
- `chapter_id: String`, `chapter_title: String`, `source_hash: String`
- `concepts: Vec<ConceptNode>` where each node has:
  - `id: String` (e.g., `"C01"`)
  - `title: String`, `section_ref: String`
  - `core_explanation: String`
  - `edge_cases_and_exceptions: Vec<String>` (crucial for high-level Statement-Based questions)
  - `common_misconceptions: Vec<String>` (crucial for realistic distractors)
  - `prerequisite_ids: Vec<String>`, `related_ids: Vec<String>`
- `formulas: Vec<FormulaSpec>` (`id`, `latex`, `variables_with_units: Vec<VariableUnit>`, `validity_conditions: Vec<String>`)
- `causal_links: Vec<CausalLink>` (`cause`, `effect`, `mechanism`, `is_necessary_and_sufficient: bool` — fuels Assertion–Reason)
- `data_tables: Vec<ExtractedTable>` (`id`, `caption`, `headers: Vec<String>`, `rows: Vec<Vec<String>>`, `units_note: Option<String>`)

### 3.2 `McqItem` (`schemas/question.rs`)
Use a tagged enum `QuestionPayload` alongside shared metadata:
- `id: Uuid`, `chapter_id: String`, `question_type: QuestionType`
- `bloom_level: BloomLevel` (`Apply`, `Analyze`, `Evaluate` — explicitly exclude `Remember` for high-level blueprints)
- `difficulty: Difficulty` (`Medium`, `Hard`, `Olympiad`)
- `tested_concept_ids: Vec<String>` (must reference valid IDs in `ConceptPack`)
- `stem: String` (self-contained, LaTeX `$...$` allowed, never says "According to the text/chapter")
- `payload: QuestionPayload`:
  - `Numerical { given_data: Vec<String>, rhai_verification_script: String, expected_unit: String }`
  - `DataBased { table_markdown: String, rhai_verification_script: Option<String> }`
  - `AssertionReason { assertion: String, reason: String }` (standard 4-choice A/R structure enforced)
  - `StatementBased { statements: Vec<String> }` (2–4 numbered statements I, II, III, IV)
  - `MatchFollowing { list_a: Vec<String>, list_b: Vec<String> }`
  - `ConceptualCase { scenario: Option<String> }`
- `options: [OptionItem; 4]` where `OptionItem` has `label: char` (`'A'..='D'`), `text: String`, `is_correct: bool`, and `distractor_misconception: Option<String>` (mandatory for all 3 wrong options)
- `correct_label: char`
- `detailed_explanation: String` (step-by-step derivation + explicit reason why each distractor is wrong)

### 3.3 `AuditReport` (`schemas/audit.rs`)
- `math_check: Option<MathCheckResult>` (`passed: bool`, `computed_value: Option<f64>`, `error: Option<String>`)
- `blind_solve: BlindSolveResult` (`chosen_label: char`, `agrees_with_key: bool`, `ambiguity_flag: bool`, `reasoning: String`)
- `critic_score: CriticScore`:
  - `stem_clarity: f32` (0–10)
  - `distractor_plausibility: f32` (0–10)
  - `cognitive_rigor: f32` (0–10)
  - `syllabus_grounding: f32` (0–10)
  - `explanation_quality: f32` (0–10)
  - `weighted_average: f32`
  - `actionable_flaws: Vec<String>`
- `refinement_attempts: u8` (max 1)
- `final_status: AuditStatus` (`Accepted`, `RejectedMath`, `RejectedBlindSolve`, `RejectedCritic`, `RejectedDuplicate`)

## 4. Strict Engineering Rules for the 4-Gate QA Engine

### Gate 1: Rhai Math Sandbox (`verification/math_sandbox.rs`)
- Configure `rhai::Engine` with `set_max_operations(10_000)`, `set_max_call_levels(16)`, and `set_max_string_size(4096)`. Disable file/IO modules.
- For `Numerical` (and math-heavy `DataBased`) items, the generator must output a Rhai script returning a map: `#{ answer: <f64>, distractors: [<f64>, <f64>, <f64>] }`.
- Validate:
  1. Script executes without error or op-limit breach.
  2. `answer` is finite (`!is_nan() && !is_infinite()`) and matches the numeric value parsed from the correct option within `1e-3` relative tolerance (or exact rounding rules).
  3. All 3 distractors are distinct from `answer` and from each other (relative difference > `1e-2`).

### Gate 2: Independent Blind Solver (`verification/blind_solver.rs`)
- Strip `correct_label`, `is_correct`, `distractor_misconception`, and `detailed_explanation` before calling the LLM.
- Route to a **different model tier/provider** if configured (`ModelTier::Critic` vs `ModelTier::Reasoning`).
- Require the solver to derive the answer from scratch and return `{ chosen_label, confidence, ambiguity_flag, reasoning }`.
- If `chosen_label != item.correct_label` OR `ambiguity_flag == true`, fail the item (send to Refiner with the solver's critique, or reject).

### Gate 3: Psychometric Rubric Critic & 1-Pass Refiner (`verification/critic.rs`)
- Automatically hard-reject (score = 0) if:
  - Any option uses lazy crutches ("All of the above", "None of the above", "Both A and B" outside valid Statement-Based formats).
  - Stem references source meta-text ("as mentioned in section 2", "according to the chapter").
  - Correct option length is more than 2.2x the average distractor length (length giveaway).
- Compute `weighted_average` across the 5 rubric scores.
- Threshold: **Accept if `weighted_average >= 8.5`**. If between `6.5` and `8.49` and `refinement_attempts == 0`, invoke `qa_refiner.j2` with `actionable_flaws`, then re-run Gates 1–3 from scratch. If still below `8.5`, mark `RejectedCritic`.

### Gate 4: Semantic Deduplication (`verification/dedup.rs`)
- Embed `format!("{} {}", item.stem, options_joined)` using the configured embedding model.
- Compare cosine similarity against all previously `Accepted` items in the same chapter stored in SQLite.
- Reject as `RejectedDuplicate` if max cosine similarity `>= 0.85`.

## 5. Model Routing & Resilience (`src/llm/`)
- Define an `#[async_trait] pub trait LlmProvider: Send + Sync`:
  - `async fn generate_structured<T: DeserializeOwned + JsonSchema>(&self, tier: ModelTier, system: &str, user: &str, temperature: f32) -> Result<LlmResponse<T>>`
  - `async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>`
- Support two built-in providers via `.env`:
  1. `openai_compat` (works with OpenAI, OpenRouter, DeepSeek, Groq, Ollama via `LLM_BASE_URL` and `LLM_API_KEY`) using `response_format: { type: "json_schema", ... }`.
  2. `gemini` (Google Gemini REST API) using `generationConfig.responseMimeType = "application/json"` and `responseSchema`.
- Allow per-tier model overrides in `.env`: `MODEL_FAST` (ingestion/extraction), `MODEL_REASONING` (question generation), `MODEL_CRITIC` (blind solver & critic), `MODEL_EMBED` (deduplication).
- Bound parallel LLM calls using `futures::stream::iter(...).buffer_unordered(config.max_concurrency)` (default `5`) with jittered exponential backoff on HTTP `429` / `5xx` and a configurable `--max-cost-usd` safety fuse.

## 6. CLI Interface (`src/main.rs`)
Implement these subcommands with `clap`:
- `qgen ingest <path> --chapter-id <id>` — Parses PDF/MD/TXT into normalized sections, tables, and formulas; saves to SQLite.
- `qgen analyze --chapter-id <id>` — Builds and caches the `ConceptPack` JSON.
- `qgen generate --chapter-id <id> --blueprint configs/blueprints/default_exam.toml --count 30 --max-cost-usd 2.00` — Runs Blueprint -> Typed Generators -> 4-Gate QA -> SQLite bank (resumable if interrupted).
- `qgen run <path> --blueprint <toml> --count 30 --out ./output/` — Full end-to-end pipeline + exports.
- `qgen export --chapter-id <id> --format json|markdown|csv --out <path>` — Exports accepted questions and telemetry summary (acceptance rate, rejection reasons, cost per accepted question).

## 7. Stepwise Execution Plan & Verification Gates
Build in these exact 5 sequential phases:

1. **Phase 1 — Project Skeleton, Schemas & Storage:** Initialize `Cargo.toml`, `error.rs`, `config.rs`, all `src/schemas/*.rs`, SQLite migrations + `storage/repo.rs`, and `.env.example`. Verify with `cargo test` covering SQLite round-trips and JSON Schema serialization.
2. **Phase 2 — Ingestion & Concept Extraction:** Implement `ingestion/` (Markdown + PDF + optional Vision OCR hook), `llm/` providers + retry + cost tracker, `configs/prompts/concept_extract.j2`, and `knowledge/extractor.rs`. Verify on `tests/fixtures/sample_chapter.md`.
3. **Phase 3 — Blueprint Planner & Typed Generators:** Implement `blueprint/planner.rs`, all 6 Jinja2 generator templates (`gen_*.j2`) with strict distractor/Bloom rules, and `generators/typed.rs`. Ensure every generated item validates against its `ConceptPack` IDs.
4. **Phase 4 — 4-Gate Adversarial QA Engine:** Implement `math_sandbox.rs` (Rhai), `blind_solver.rs`, `critic.rs`, `dedup.rs`, and the 1-retry Refiner loop in `verification/mod.rs`. Write thorough unit tests in `tests/math_sandbox_tests.rs` (testing valid scripts, infinite-loop protection, NaN/duplicate-option rejection) and `tests/dedup_tests.rs`.
5. **Phase 5 — Pipeline Orchestrator, CLI, Exporters & Mock Integration Test:** Wire `pipeline.rs` with SQLite checkpointing, `main.rs` CLI, `export/` (JSON, Markdown, CSV), and `tests/pipeline_mock_tests.rs` running the full end-to-end pipeline against a deterministic `MockLlmProvider` that exercises acceptance, math failure, blind-solver disagreement, critic refinement, and deduplication.

**Final Acceptance Check:** Before finishing, run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`, and print a concise summary of how to configure `.env` and run `qgen run` on a sample chapter.
