# `qgen-rs` — Agent Persistent State & Resume Protocol

> Auto-loaded by Antigravity. Keep compact (< 24 KB). Update after every phase gate.
> **Resume Protocol:** Read `Current Cursor`, run the verification command for `Last Completed`, and continue from `Next Action`.

## Current Cursor
- **Active Phase:** Complete (All 5 Phases + Global CLI, MCP, QA-JSON, BYO-API, Usability, Security Hardening & Resilient PDF/Host-Agent Upgrade Verified)
- **Last Completed:** Added `agririse` export format (`src/export/agririse.rs`, `--format agririse`, `--course-code`/`--topic`/`--exam-type`/`--difficulty`, MCP `qgen_export` support, and automatic `agririse_questions.json` in `export_all_formats`), plus exported 210 verified `ch11_transcription` MCQs into AgriRise bulk-upload format (`agririse_questions.json`).
- **Verified Commands:** `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` (24 unit + 2 dedup + 7 math + 1 e2e mock + 5 security = 39/39 passed), `cargo install --path . --force`, live `ch11_transcription` AgriRise export + schema validation
- **Next Action:** Use `qgen export --format agririse` (or `qgen_export` via MCP) for any extracted chapter to produce `agririse_questions.json` ready for AgriRise's Admin Bulk Uploader ("Pick .JSON File").

## Phase Gates
- [x] **Step 0:** `AGENTS.md` created at workspace root
- [x] **Phase 1:** `Cargo.toml`, `.env.example`, `error.rs`, `config.rs`, `schemas/*.rs`, `storage/{mod,repo}.rs`, `lib.rs`, `main.rs` stub -> Gate: `cargo clippy --all-targets -- -D warnings && cargo test` (3 passed)
- [x] **Phase 2:** `ingestion/*`, `llm/*`, `configs/prompts/concept_extract.j2`, `knowledge/*`, `tests/fixtures/sample_chapter.md` -> Gate: clippy + test (6 passed)
- [x] **Phase 3:** `configs/blueprints/*.toml`, `blueprint/*`, `configs/prompts/gen_*.j2`, `generators/*` -> Gate: clippy + test (9 passed)
- [x] **Phase 4:** `configs/prompts/qa_*.j2`, `verification/*`, `tests/math_sandbox_tests.rs`, `tests/dedup_tests.rs` -> Gate: clippy + test (18 passed)
- [x] **Phase 5:** `pipeline.rs`, `main.rs`, `export/*`, `README.md`, `tests/pipeline_mock_tests.rs` -> Gate: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` (19 passed)
- [x] **CLI + MCP + QA-JSON Extension:** `src/mcp.rs`, `src/export/qa.rs`, embedded prompts/blueprints, `cargo install --path .` -> Gate: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` (21 passed) + `/tmp` CLI & stdio MCP smoke test
- [x] **BYO-API + CLI/MCP Guide:** Removed hardcoded default models, added `--provider`/`--base-url`/`--api-key`/`--model`/`--embed-model` overrides, optional Gate 4 skip without `MODEL_EMBED`, `docs/CLI_AND_MCP_GUIDE.md` -> Gate: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` (25 passed) + `/tmp` verify
- [x] **Reliability & Usability Pass:** Shared `post_json_checked`, provider `json_object` fallback + `oneOf->anyOf`/`format` strip, `~/.config/qgen/.env` fallback, `qgen list` / `qgen_list`, `--retry-rejected` / `--force` -> Gate: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` (26 passed) + `/tmp` verify
- [x] **Security Hardening Pass:** `#![forbid(unsafe_code)]`, `.gitignore`, `security.rs`, secret redaction + override key clearing, TLS 1.2 + no redirects + IMDS/SSRF/16MB HTTP bounds, Rhai memory bounds, `pdftoppm` `--`/50p/0700 temp, CWE-1236 CSV, symlink refusal + 0600 perms, 4MB MCP framing, `tests/security_tests.rs` -> Gate: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` (34 passed) + `/tmp` security check
- [x] **Resilient PDF & Host-Agent Upgrade:** Multi-backend PDF extractor (`pdf-extract` -> `pdftotext`/macOS `PDFKit`/`lopdf`), `--chapter` TOC resolver & `--pages` range slicing, `sha256_file_bounded`, Gate 4 lexical Jaccard fallback, staggered concept coverage, atomic batch pre-validation, MCP default `count = 30` & host-agent CLI/MCP workflow -> Gate: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` (37 passed) + real Chapter 11 PDF end-to-end extract (30 MCQs)

## Architectural Invariants (Do Not Break)
1. **Layout & Edition:** Single Cargo package in `/Users/devidatta/Desktop/QUESTION EXTRACTOR/qgen-rs/`, Rust 2021 edition (MSRV 1.80+).
2. **Never single-pass raw chunks:** Always Ingestion (`ChapterDoc`) -> Multi-pass Concept Extraction (`ConceptPack`) -> Blueprint (`Vec<QuestionSlot>`) -> Typed Generators (`McqItem`) -> 4-Gate QA (`AuditReport`).
3. **LLM Schemas:** All LLM-facing structs derive `Serialize, Deserialize, JsonSchema, Debug, Clone`. Shared normalizer in `src/llm/mod.rs` sanitizes `schemars` JSON for OpenAI `strict: true` and Gemini `responseSchema` (inline `$ref`, nullable conversion, strip `$schema`).
4. **Rhai Math Sandbox (`verification/math_sandbox.rs`):** `Engine::new()` (no FS/IO), `set_max_operations(10_000)`, `set_max_call_levels(16)`, `set_max_string_size(4096)`, `disable_symbol("eval")`. Expect `#{ answer, distractors: [3] }` (accept `INT` and `FLOAT`). Match option value within `1e-3` rel tol (`1e-6` abs near 0); distractors pairwise distinct `> 1e-2` rel diff.
5. **4-Gate QA Policy:**
   - Gate 1 fail -> `RejectedMath` immediately.
   - Gate 2 (Blind Solver, key/explanation stripped) fail -> if `refinement_attempts == 0`, 1-pass `qa_refiner.j2` + re-run Gates 1–3; if still failing -> `RejectedBlindSolve`.
   - Gate 3 (Critic) hard-reject (`score = 0.0`, `RejectedCritic` no retry) on: lazy crutches outside valid Statement-Based, source meta-text in stem, `correct_len > 2.2 * avg_distractor_len`. Weighted avg `>= 8.5` accepts; `6.5..8.5` & `refinement_attempts == 0` refines once + re-runs Gates 1–3; else `RejectedCritic`.
   - Gate 4 (Dedup) serialized check-and-insert under mutex -> reject as `RejectedDuplicate` if max cosine similarity `>= 0.85`.
6. **SQLite & PDF:** `rusqlite` (`bundled`) wrapped in `Arc<tokio::sync::Mutex<Connection>>` + `spawn_blocking`; checkpoint slots in `generation_slots` for resumability. `pdf_extract` wrapped in `spawn_blocking` + `catch_unwind`; `pdftoppm` absent locally so Vision OCR checks runtime availability and errors cleanly if missing.
