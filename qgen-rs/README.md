# `qgen-rs` — High-Rigor Chapter-Wise AI MCQ Engine

> See the repository **[README](../README.md)** for the full pure-typography overview of how `qgen` works and why educators need it, and **[CLI & MCP Usage Guide](docs/CLI_AND_MCP_GUIDE.md)** for full command and MCP workflows.

`qgen-rs` ingests chapter-wise educational material (Markdown, plain text, or PDF), distills a structured `ConceptPack` (concepts, edge cases, misconceptions, formulas with units, causal links, and tables), plans an exam blueprint, generates schema-enforced MCQs across 6 archetypes, and filters every item through an adversarial 4-gate QA pipeline before persisting to SQLite and exporting to JSON, printable Markdown, and LMS/Anki CSV.

## Architecture

1. **Layout-Aware Ingestion (`src/ingestion/`)**: `pulldown-cmark` AST parser preserving heading hierarchy, Markdown tables, and LaTeX equations; `pdf-extract` (panic-guarded in `spawn_blocking`) with optional `pdftoppm` -> Vision LLM OCR fallback for scanned PDFs.
2. **Multi-Pass Concept Extraction (`src/knowledge/`)**: Token-windowed `ModelTier::Fast` extraction followed by ID normalization and cross-subtopic graph linking.
3. **Blueprint Planner & Typed Generators (`src/blueprint/`, `src/generators/`)**: Hamilton apportionment over `configs/blueprints/*.toml` (`Apply`, `Analyze`, `Evaluate` only) and `minijinja` + `schemars` generation for `Numerical`, `DataBased`, `AssertionReason`, `StatementBased`, `ConceptualCase`, and `MatchFollowing`.
4. **4-Gate Adversarial QA (`src/verification/`)**:
   - **Gate 1 (`math_sandbox.rs`)**: Embedded `rhai` engine (`10,000` op limit, no IO/`eval`), numeric tolerance check (`1e-3`), and pairwise distractor distinctness (`> 1e-2`).
   - **Gate 2 (`blind_solver.rs`)**: Strips answer key, distractors, explanation, and verification script; solves from scratch via `ModelTier::Critic`.
   - **Gate 3 (`critic.rs`)**: Hard-rejects lazy crutches, source meta-text, and `> 2.2x` correct-option length giveaways; scores 5 psychometric dimensions (accept `>= 8.5`, 1-pass `qa_refiner.j2` on `6.5..8.5`).
   - **Gate 4 (`dedup.rs`)**: Embedding cosine similarity filter against accepted SQLite bank (reject if `>= 0.85`).
5. **Resumable SQLite Pipeline & Exporters (`src/storage/`, `src/pipeline.rs`, `src/export/`)**: Bundled SQLite with source-hash caching, per-slot checkpointing, `--max-cost-usd` budget ceiling, and JSON/Markdown/CSV exports with telemetry.

## Bring Your Own API & Configuration (`.env`)

No default LLM models are hardcoded. Copy `.env.example` to `.env` and fill in any OpenAI-compatible or Gemini API endpoint and model name (or pass `--provider`, `--base-url`, `--api-key`, `--model` on the CLI).

See the full step-by-step **[CLI & MCP Usage Guide](docs/CLI_AND_MCP_GUIDE.md)** for provider templates, CLI workflows, `qa-json` output format, and Antigravity/IDE MCP integration.

## Install Global CLI & Antigravity MCP

```bash
cargo install --path .
qgen --help
```

Built-in prompt templates and blueprint presets (`default_exam`, `stem_rigorous`) are embedded into `qgen`, so it runs from any directory.

To register `qgen` as an Antigravity stdio MCP server (`~/.gemini/config/mcp_config.json`):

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

## CLI Quick Reference

```bash
# End-to-end run from any directory
qgen --env-file .env run chapter.md --blueprint default_exam --count 30 --max-cost-usd 2.00 --out ./output

# Or pass API & model directly on CLI
qgen run chapter.md --provider openai_compat --base-url https://openrouter.ai/api/v1 --api-key "$KEY" --model "your-model" --out ./output

# Export compact Q1. / A)-D) / Answer: X JSON or plain text
qgen export --chapter-id thermo_01 --format qa-json --out ./output/qa_questions.json
qgen export --chapter-id thermo_01 --format qa --out ./output/qa.txt
```

## Security Controls

- **Memory Safety & Zero `unsafe`:** Enforces `#![forbid(unsafe_code)]` across library and binary crates.
- **Secret Hygiene:** `TierEndpoint` redacts `api_key` in `Debug` output and skips serializing secrets; `.gitignore` excludes `.env`, `*.db`, and outputs; SQLite DBs and exports get `0600` Unix permissions; redirecting `base_url` without a new `api_key` clears preconfigured secrets.
- **SSRF & Transport Hardening:** TLS 1.2+ (`rustls`), HTTP redirects disabled (`Policy::none()`), metadata IPs (`169.254.169.254`, `metadata.google.internal`, link-local) and remote plaintext HTTP blocked, model/header injection validated, HTTP responses capped at 16 MB.
- **Sandbox & Input Bounds:** Rhai scripts bounded (`10,000` ops, `256` array items, `64` map entries, `4096` strings, `16 KB` script cap, `eval`/IO disabled); `pdftoppm` uses `--` argument guard, canonical paths, max 50 pages, `0700` temp dirs; bounded file reads (`64 MB`) and MCP lines (`4 MB`); CWE-1236 CSV formula neutralization; symlink overwrite refusal.

## Verification

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
