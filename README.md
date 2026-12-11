# `qgen`

**A chapter-wise, exam-grade multiple-choice question compiler in Rust.**

> **Core Invariant** — `qgen` never prompts an LLM directly on raw text chunks. Every question is compiled from a normalized chapter document, distilled into a structured concept graph, assigned to a psychometric blueprint slot, schema-enforced across six question archetypes, and verified through four adversarial quality gates before reaching SQLite or disk.

```text
  01 INGESTION         ──►  02 CONCEPT GRAPH   ──►  03 BLUEPRINT      ──►  04 GENERATION
  .md · .txt · .pdf         ConceptPack             Hamilton Split         6 Typed Schemas
  AST + Tables + LaTeX      Edges + Formulas        Apply / Analyze /      Distractor Tags
  TOC / Page Slicing        Misconceptions          Evaluate Only          No Raw Chunking
                                                                                   │
       ┌───────────────────────────────────────────────────────────────────────────┘
       ▼
  05 4-GATE QA:  Rhai Math (1e-3) ──► Blind Solver ──► Critic (>=8.5) ──► Mutex Dedup ──► SQLite
```

---

## Why Educators Need This

Generating multiple-choice questions with a chat prompt feels effortless—until an educator reads thirty outputs closely enough to put them on a real exam. Naive single-pass generation breaks down in predictable, systematic ways that force teachers to spend more time auditing and rewriting questions than writing them from scratch.

| Failure Mode of Raw Prompting | What Happens in Practice | How `qgen` Eliminates It Structurally |
| :--- | :--- | :--- |
| **1. Recall Bias** | Prompts default to surface-level trivia (*"According to the chapter, what is..."*) and Bloom *Remember* items. | Blueprints restrict slots strictly to `Apply`, `Analyze`, and `Evaluate` across `Medium`, `Hard`, and `Olympiad` difficulty; stems mentioning *"according to the text/chapter"* are hard-rejected. |
| **2. Arithmetic & Rounding Drift** | LLMs hallucinate intermediate algebra, drop unit conversions, or round differently between stem and key. | Every `Numerical` (and quantitative `DataBased`) item must emit a `rhai_verification_script` executed in a pure-Rust sandbox; computed values must match the key within `1e-3` relative tolerance and keep all four choices `> 1e-2` apart. |
| **3. Test-Taking Giveaways** | Students spot correct answers without knowing the material because the right option is twice as long, or distractors hide behind *"All of the above"* / *"Both A and B"*. | Deterministic critic rules hard-reject length giveaways (`correct_len > 2.2 × avg_distractor_len`) and lazy crutches outside `StatementBased`; every wrong option requires an explicit `distractor_misconception`. |
| **4. Ambiguous Keys** | An item makes sense to the author while generating it, yet another reader finds two defensible answers. | Gate 2 strips the answer key, distractors, explanation, and Rhai script and asks an independent Blind Solver to solve from scratch. Any disagreement or ambiguity triggers revision or rejection. |
| **5. Front-Loaded Repetition** | Asking for 30 questions yields 12 near-duplicates clustered on the opening two pages of a chapter. | Pass 1/2 extraction builds a deduplicated `ConceptPack` first; the planner staggers concept assignments evenly across all six archetypes; Gate 4 rejects near-duplicates via cosine (`>= 0.85`) or lexical Jaccard (`>= 0.72`) similarity. |
| **6. Vendor Lock-In & Runaway Spend** | Hardcoded endpoints fail when an educator switches models, runs local open-weights models, or loses network halfway through a 100-question bank. | Bring any OpenAI-compatible API, Google Gemini endpoint, local Ollama/vLLM, or host AI assistant over MCP with zero hardcoded models. Every slot checkpoints into SQLite under an explicit `--max-cost-usd` ceiling. |

Educators do not need a faster way to produce questionable drafts. They need a compiler that refuses to emit an exam item until its math executes cleanly, its distractors represent real student misconceptions, an independent solver agrees unambiguously on the answer, and the full syllabus chapter is covered proportionally.

---

## How It Works

### End-to-End Architecture

```text
  ┌───────────────────────────────────────────────────────────────────────────────────────┐
  │ 1. INGESTION                           src/ingestion/                                 │
  │    Markdown (.md/.txt) ──► pulldown-cmark AST (headings, tables, $...$ / $$...$$)     │
  │    PDF (.pdf)          ──► pdf-extract ─► pdftotext ─► PDFKit ─► lopdf ─► Vision OCR  │
  │    Targeting           ──► --chapter <name|num> TOC resolver or --pages <range>       │
  └───────────────────────────────────────────┬───────────────────────────────────────────┘
                                              ▼  ChapterDoc (SHA-256 cached in SQLite)
  ┌───────────────────────────────────────────────────────────────────────────────────────┐
  │ 2. CONCEPT GRAPH EXTRACTION            src/knowledge/                                 │
  │    Pass 1 (Windowed)   ──► ~3k-token windows ─► ConceptNode, FormulaSpec, CausalLink  │
  │                            Captures edge_cases_and_exceptions & common_misconceptions │
  │    Pass 2 (Cross-Link) ──► Normalizes C01../F01.. IDs, merges overlaps, links graph   │
  └───────────────────────────────────────────┬───────────────────────────────────────────┘
                                              ▼  ConceptPack (persisted in SQLite)
  ┌───────────────────────────────────────────────────────────────────────────────────────┐
  │ 3. BLUEPRINT PLANNING                  src/blueprint/                                 │
  │    Hamilton apportionment (largest remainder) over type, Bloom & difficulty weights   │
  │    Redistributes weights if tables/formulas absent; interleaves slots evenly          │
  │    Staggers concept offsets across archetypes for broad syllabus coverage             │
  └───────────────────────────────────────────┬───────────────────────────────────────────┘
                                              ▼  Vec<QuestionSlot>
  ┌───────────────────────────────────────────────────────────────────────────────────────┐
  │ 4. TYPED GENERATION                    src/generators/                                │
  │    minijinja templates + schemars JSON Schema across 6 QuestionPayload variants       │
  │    Strict schema mode with automatic json_object fallback for non-strict providers    │
  │    Host-agent alternative: --prepare / --import-* (CLI or MCP without external key)   │
  └───────────────────────────────────────────┬───────────────────────────────────────────┘
                                              ▼  McqItem (A..D + 3 Distractor Rationales)
  ┌───────────────────────────────────────────────────────────────────────────────────────┐
  │ 5. 4-GATE ADVERSARIAL QA               src/verification/                              │
  │                                                                                       │
  │    [ McqItem ]                                                                        │
  │        │                                                                              │
  │        ▼                                                                              │
  │    Gate 1 · Rhai Math Sandbox (10k ops, no IO/eval, 1e-3 tol, >1e-2 distractor gap)   │
  │        ├── fail ───────────────────────────────────────────────► RejectedMath         │
  │        ▼ pass                                                                         │
  │    Gate 2 · Blind Solver (key, rationale & script stripped; Critic tier @ temp 0.0)   │
  │        ├── disagree / ambiguous ──► [0 retries?] ──yes──► qa_refiner.j2 ─► Gates 1–3  │
  │        │                              └─no─────────────────────► RejectedBlindSolve   │
  │        ▼ agrees                                                                       │
  │    Gate 3 · Rubric Critic (hard-reject rules + 5-dimension weighted psychometric avg) │
  │        ├── hard-reject (crutches, meta-text, >2.2x length) ────► RejectedCritic       │
  │        ├── score 6.5..<threshold ─► [0 retries?] ──yes──► qa_refiner.j2 ─► Gates 1–3  │
  │        ├── score <6.5 or retried ──────────────────────────────► RejectedCritic       │
  │        ▼ score >= threshold (default 8.5 / 10)                                        │
  │    Gate 4 · Dedup under Mutex (cosine >= 0.85 w/ MODEL_EMBED; else Jaccard >= 0.72)   │
  │        ├── duplicate ──────────────────────────────────────────► RejectedDuplicate    │
  │        ▼ unique                                                                       │
  │    [ Accepted ] ──► SQLite Bank + Slot Checkpoint ──► 6 Export Formats                │
  └───────────────────────────────────────────────────────────────────────────────────────┘
```

### Stage Breakdown

#### 1. Layout-Aware Ingestion (`qgen-rs/src/ingestion/`)
Educational chapters fail when equations lose their operators or tables collapse into illegible word soup.
- **Markdown & Text**: Parsed via `pulldown-cmark` AST so heading hierarchy (`#`, `##`, `###`), pipe tables, and inline/display LaTeX spans stay attached to their parent sections.
- **Multi-Backend PDF Extraction**: Tries pure-Rust `pdf-extract` (panic-guarded in `spawn_blocking`), then `pdftotext`, macOS `PDFKit`, and `lopdf`. If text density remains under 80 alphanumeric characters on non-trivial files, falls back to `pdftoppm` rendering (capped at 50 pages in `0700` temp directories) + Vision LLM OCR.
- **Targeted Textbook Slicing**: Extract an entire textbook once or target a specific chapter via `--chapter 11` / `--chapter "Transcription"` (resolved from the PDF outline/TOC) or `--pages 274-301`.
- **Content Hashing**: Computes a bounded SHA-256 hash (`64 MB` text cap, `256 MB` PDF cap) combined with page/chapter selectors so re-running an unchanged source skips re-ingestion and re-analysis automatically.

#### 2. Multi-Pass Concept Graph Extraction (`qgen-rs/src/knowledge/`)
- **Pass 1 (Windowed Extraction)**: Splits the chapter at section boundaries into ~3,000-token windows (`SectionWindow`) while keeping parent headings, tables, and formulas intact, then calls `ModelTier::Fast` concurrently.
- **Pass 2 (Graph Synthesis)**: Deduplicates concept titles across windows, remaps local identifiers to canonical IDs (`C01..`, `F01..`), merges edge cases and misconceptions, and synthesizes prerequisite, related, and causal edges (`is_necessary_and_sufficient`) across subtopics.
- **Why `ConceptPack` Matters**: Separating *knowledge extraction* from *question authoring* gives every generator slot explicit edge cases (for multi-statement traps), explicit misconceptions (for plausible distractors), verified units (for numericals), and causal chains (for Assertion–Reason items).

#### 3. Blueprint Planning (`qgen-rs/src/blueprint/`, `qgen-rs/configs/blueprints/`)
Two built-in TOML presets come compiled into the binary (and any custom `.toml` file can be passed via `--blueprint`):

| Preset | Archetype Mix | Bloom Mix (`Apply` / `Analyze` / `Evaluate`) | Difficulty Mix (`Medium` / `Hard` / `Olympiad`) | Critic Threshold |
| :--- | :--- | :--- | :--- | :--- |
| `default_exam` | `20%` Numerical · `15%` DataBased · `15%` AssertionReason · `20%` StatementBased · `20%` ConceptualCase · `10%` MatchFollowing | `35%` / `40%` / `25%` | `25%` / `55%` / `20%` | `8.5 / 10` |
| `stem_rigorous` | `35%` Numerical · `25%` DataBased · `20%` AssertionReason · `10%` StatementBased · `5%` ConceptualCase · `5%` MatchFollowing | `30%` / `45%` / `25%` | `15%` / `55%` / `30%` | `8.5 / 10` |

Slot assignment uses **Hamilton (largest-remainder) apportionment** so slot counts sum strictly to `--count` (up to `500` per run, default `30`), redistributes `DataBased` or `Numerical` weights cleanly when a qualitative chapter lacks tables or formulas, interleaves archetypes rather than grouping identical question styles back-to-back, and staggers concept indices across archetypes so the full chapter is exercised.

#### 4. The Six Question Archetypes (`qgen-rs/src/schemas/question.rs`)

| Archetype | `QuestionPayload` Fields | Grounding & Verification Rule |
| :--- | :--- | :--- |
| `Numerical` | `given_data`, `rhai_verification_script`, `expected_unit` | Must execute in Rhai returning `#{ answer, distractors: [d1, d2, d3] }`; matches key within `1e-3`. |
| `DataBased` | `table_markdown`, optional `rhai_verification_script` | Grounded in extracted tables; runs Gate 1 Rhai check whenever a verification script is attached. |
| `AssertionReason` | `assertion`, `reason` | Grounded in `CausalLink`s; tests truth value and whether `R` correctly explains `A`. |
| `StatementBased` | `statements` (numbered I–IV) | Draws from `edge_cases_and_exceptions`; sole archetype permitted combination-style choices. |
| `ConceptualCase` | optional `scenario` | Applies multiple linked concepts to an unseen physical, biological, or analytical situation. |
| `MatchFollowing` | `list_a`, `list_b` | Pairs 3–4 related concepts cleanly without trivial 1-to-1 giveaway cues. |

Every `McqItem` enforces A–D option order, a single `is_correct: true` matching `correct_label`, a step-by-step `detailed_explanation`, and a non-empty `distractor_misconception` on all three incorrect options.

#### 5. Adversarial 4-Gate QA & 1-Pass Refiner (`qgen-rs/src/verification/`)
- **Gate 1 — Sandboxed Rhai Math Engine**: Runs inside `rhai::Engine::new()` with `10,000` max operations, `16` call levels, `4,096`-byte strings, `256`-element arrays, `64`-entry maps, `32`-level expression depth, `16 KB` script cap, and `eval`/IO/print disabled. Parses scientific notation and LaTeX (`a \times 10^{n}`) from the correct option, asserts `<= 1e-3` relative error (`<= 1e-6` near `0`), and verifies all four numeric choices differ by `> 1e-2` relative separation.
- **Gate 2 — Independent Blind Solver**: Strips `correct_label`, `is_correct`, `distractor_misconception`, `detailed_explanation`, and `rhai_verification_script`, then prompts `ModelTier::Critic` at `temperature = 0.0` to solve from scratch. Any disagreement or `ambiguity_flag = true` triggers one refinement pass (or rejects as `RejectedBlindSolve`).
- **Gate 3 — Deterministic Guardrails + 5-Dimension Rubric Critic**:
  - *Hard-rejects (`score = 0.0`, no retry)*: `"both a and b"` / `"both (a) and (b)"`, `"all of the above"` / `"none of the above"` / `"all of these"` / `"none of these"` outside `StatementBased`, source meta-phrases (`"according to the text"`, `"according to the chapter"`, `"in section "`, etc.), and correct options longer than `2.2 ×` the distractor average.
  - *Psychometric rubric weights*: `stem_clarity` (`0.20`), `distractor_plausibility` (`0.25`), `cognitive_rigor` (`0.25`), `syllabus_grounding` (`0.15`), `explanation_quality` (`0.15`). Scores `>= 8.5` pass; `6.5..<8.5` get one pass through `qa_refiner.j2` and re-enter Gates 1–3; lower or persistently failing items reject as `RejectedCritic`.
- **Gate 4 — Deduplication**: Under an async mutex, compares accepted questions in SQLite for the chapter using embedding cosine similarity (`>= 0.85` rejects) when `MODEL_EMBED` is set, or an offline token-Jaccard fallback (`>= 0.72` rejects) when running single-model or host-agent setups without an embedding endpoint.

---

## Installation & Quick Start

Requires **Rust 1.80+** (`cargo`). Built-in prompts (`configs/prompts/*.j2`) and blueprint presets (`default_exam`, `stem_rigorous`) are compiled directly into the `qgen` binary so it runs from any working directory. Optional: install `poppler` (`pdftotext` / `pdftoppm`) if working with complex or scanned PDFs.

```bash
git clone https://github.com/devidatta008/qgen.git
cd qgen/qgen-rs
cargo install --path .
qgen --help
```

### Bring Your Own API (Zero Hardcoded Models)

Configure credentials via CLI flags, `--env-file`, `./.env`, `~/.config/qgen/.env`, or process environment variables:

```env
# OpenAI-compatible (OpenRouter, OpenAI, DeepSeek, Groq, Together, vLLM)
LLM_PROVIDER=openai_compat
LLM_BASE_URL=https://openrouter.ai/api/v1
LLM_API_KEY=your-api-key
LLM_MODEL=your-chat-model
# Optional: separate Fast / Reasoning / Critic / Embed models or Critic endpoint
# MODEL_FAST=
# MODEL_REASONING=
# MODEL_CRITIC=
# MODEL_EMBED=
```

Google Gemini (`LLM_PROVIDER=gemini`, `GEMINI_API_KEY=...`) and local unauthenticated Ollama/vLLM (`http://localhost:11434/v1`) work identically. If a provider rejects strict JSON schema mode (`400`/`422`), `qgen` automatically falls back to `json_object` mode with the schema embedded in the system prompt.

---

## Workflows

### 1. One-Command End-to-End Pipeline

```bash
# From a Markdown chapter
qgen --env-file .env run chapter.md \
  --blueprint default_exam \
  --count 30 \
  --max-cost-usd 2.00 \
  --out ./output

# Targeting a single chapter inside a multi-chapter textbook PDF
qgen --env-file .env run textbook.pdf \
  --chapter 11 \
  --blueprint stem_rigorous \
  --count 30 \
  --out ./output
```

### 2. Resumable Stage-by-Stage Workflow

Every stage persists into SQLite (`--db`, defaults to `qgen.db`), so interrupted runs resume cleanly without regenerating finished slots:

```bash
qgen --db bank.db ingest textbook.pdf --pages 274-301 --chapter-id ch11
qgen --db bank.db --env-file .env analyze --chapter-id ch11
qgen --db bank.db --env-file .env generate --chapter-id ch11 --count 30 --max-cost-usd 2.00

# Inspect chapter counts, ConceptPack status, and spend anytime
qgen --db bank.db list

# Re-run only rejected slots (preserving Accepted items) or clear checkpoints
qgen --db bank.db --env-file .env generate --chapter-id ch11 --count 30 --retry-rejected
```

### 3. Host-Agent / Zero-External-Key Mode & MCP Server

Run `qgen` as a newline-delimited JSON-RPC 2.0 stdio MCP server (`qgen mcp`), keeping stdout strictly clean for protocol frames and logging to `stderr`:

```json
{
  "mcpServers": {
    "qgen": {
      "command": "qgen",
      "args": ["mcp"],
      "env": {
        "LLM_PROVIDER": "openai_compat",
        "LLM_BASE_URL": "https://your-endpoint/v1",
        "LLM_API_KEY": "your-api-key",
        "LLM_MODEL": "your-model-name",
        "QGEN_DB_PATH": "/path/to/qgen.db"
      }
    }
  }
}
```

Exposed MCP tools: `qgen_ingest`, `qgen_analyze`, `qgen_generate`, `qgen_run`, `qgen_export`, `qgen_list`. When no external `LLM_API_KEY` is configured, `qgen analyze --prepare` / `qgen generate --prepare` (or the MCP tools directly) emit structured windows, schemas, and blueprint slots so a host AI assistant can supply `ConceptPack` / `McqItem` payloads back into `--import-concepts` / `--import-questions` for deterministic Rhai math checks, hard-reject rules, deduplication, and SQLite persistence.

---

## Export Formats

`qgen run` writes five formats into `--out`, and `qgen export --format <fmt>` generates any of the six on demand:

| Format Flag | Default File | Structure & Use Case |
| :--- | :--- | :--- |
| `qa-json` | `qa_questions.json` | Compact structured JSON with numbered `Q1. ... / A)-D) / Answer: X` blocks + telemetry. |
| `qa` | *(via `export`)* | Clean plain-text question & answer blocks separated by blank lines. |
| `json` | `questions.json` | Full `McqItem` objects, complete `AuditReport` scores/traces, and token/cost telemetry. |
| `markdown` | `exam.md` | Printable exam paper followed by a separated answer key and step-by-step derivations. |
| `csv` | `anki.csv` | RFC-4180 flat import for LMS/Anki with CWE-1236 spreadsheet formula neutralization. |
| `agririse` | `agririse_questions.json` | Bulk-upload JSON schema supporting `--course-code`, `--topic`, `--exam-type`, and `--difficulty`. |

---

## Security & Reliability Controls

- **Memory Safety**: `#![forbid(unsafe_code)]` enforced across both library and binary crates.
- **Secret Hygiene**: `TierEndpoint` redacts `api_key` in `Debug` output and skips serializing secrets; redirecting `base_url` without a new `api_key` clears preconfigured keys; SQLite files and exports are written with `0600` Unix permissions; symlink write destinations and `..` path traversals are refused.
- **Transport & SSRF Guardrails**: TLS 1.2+ (`rustls`), HTTP redirects disabled (`Policy::none()`), cloud metadata/link-local hosts (`169.254.169.254`, `metadata.google.internal`) and non-loopback plaintext HTTP rejected, HTTP responses capped at `16 MB`, model/header injection characters validated.
- **Bounded Inputs & Sandboxing**: Bounded file reads (`64 MB` text / `256 MB` PDF), `4 MB` MCP frame cap, `10,000`-op Rhai math sandbox with no IO/`eval`, and `--` argument guards on `pdftoppm`/`pdftotext` subprocess invocations.

---

## Verification

```bash
cd qgen-rs
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Test coverage spans unit tests across schemas/config/ingestion/blueprint/QA/export alongside integration suites in `qgen-rs/tests/` (`math_sandbox_tests.rs`, `dedup_tests.rs`, `pipeline_mock_tests.rs`, and `security_tests.rs`).

---

## Repository Layout

```text
.
├── README.md                              # Pure-typography architectural overview
├── SPEC.md                                # Original engineering specification
├── AGENTS.md                              # Persistent agent phase ledger
└── qgen-rs/
    ├── Cargo.toml                         # Single Rust 2021 package (MSRV 1.80)
    ├── .env.example                       # BYO-API & model tier template
    ├── configs/
    │   ├── blueprints/                    # default_exam.toml, stem_rigorous.toml
    │   └── prompts/                       # 10 minijinja (.j2) prompt templates
    ├── docs/
    │   └── CLI_AND_MCP_GUIDE.md           # Full CLI, provider, and MCP reference
    ├── src/
    │   ├── ingestion/                     # Markdown AST, multi-backend PDF, windowing
    │   ├── knowledge/                     # 2-pass ConceptPack graph extractor
    │   ├── blueprint/                     # Hamilton apportionment slot planner
    │   ├── generators/                    # Schema-enforced 6-archetype generator
    │   ├── verification/                  # Rhai sandbox, Blind Solver, Critic, Dedup
    │   ├── storage/                       # Bundled SQLite + slot checkpointing
    │   ├── export/                        # qa-json, qa, json, markdown, csv, agririse
    │   ├── llm/                           # OpenAI-compat, Gemini, retry, cost tracker
    │   ├── schemas/                       # Shared serde + schemars contracts
    │   ├── mcp.rs                         # Stdio JSON-RPC 2.0 MCP server
    │   ├── pipeline.rs                    # Resumable end-to-end orchestrator
    │   └── security.rs                    # SSRF, bounds, permissions, sanitization
    └── tests/                             # Mock pipeline, math, dedup, security suites
```
