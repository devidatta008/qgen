# `qgen` CLI & MCP Usage Guide

`qgen` is a standalone Rust binary (`~/.cargo/bin/qgen`) and stdio MCP server with **zero hardcoded LLM models**. You can bring any OpenAI-compatible API (OpenAI, OpenRouter, DeepSeek, Groq, Together, vLLM, Ollama) or Google Gemini API and any model name.

---

## 1. Quick Verification

```bash
qgen --help
```

Built-in prompt templates and blueprint presets (`default_exam`, `stem_rigorous`) are compiled into `qgen`, so you can run `qgen` from **any directory**.

---

## 2. Bring Your Own API & Models

Configure credentials in one of three ways (highest priority wins):

1. **CLI flags** (per command): `--provider`, `--base-url`, `--api-key`, `--model`, `--embed-model`
2. **Environment file**: `--env-file /path/to/.env`, local `./.env`, or global `~/.config/qgen/.env`
3. **Process / MCP `env` block**: `LLM_PROVIDER`, `LLM_BASE_URL`, `LLM_API_KEY` (or `GEMINI_API_KEY`), `LLM_MODEL` (or per-tier `MODEL_FAST`, `MODEL_REASONING`, `MODEL_CRITIC`), and optional `MODEL_EMBED`.

> **Note on `MODEL_EMBED` & Non-Strict Providers:** If `MODEL_EMBED` is left blank, Gate 4 logs a warning and skips embedding dedup so single-model endpoints work out of the box. And if an OpenAI-compatible provider (Groq, DeepSeek, Ollama) or Gemini endpoint rejects strict JSON schema mode (`400`/`422`), `qgen` automatically falls back to `json_object` mode with the schema embedded in the system prompt.

### Provider `.env` Templates

#### OpenRouter / DeepSeek / Groq / OpenAI-compatible
```env
LLM_PROVIDER=openai_compat
LLM_BASE_URL=https://openrouter.ai/api/v1
LLM_API_KEY=your-api-key
LLM_MODEL=your-preferred-chat-model
# Optional:
# MODEL_EMBED=your-embedding-model
```

#### Google Gemini
```env
LLM_PROVIDER=gemini
GEMINI_API_KEY=your-gemini-key
LLM_MODEL=your-gemini-model
# Optional:
# MODEL_EMBED=your-gemini-embedding-model
```

#### Local Ollama / vLLM (no API key needed)
```env
LLM_PROVIDER=openai_compat
LLM_BASE_URL=http://localhost:11434/v1
LLM_MODEL=your-local-model
```

#### Mix Different Models per Tier (Optional)
```env
MODEL_FAST=cheap-fast-model
MODEL_REASONING=strong-reasoning-model
MODEL_CRITIC=independent-critic-model
# Optional independent Critic endpoint:
# CRITIC_PROVIDER=gemini
# CRITIC_API_KEY=your-other-key
```

---

## 3. CLI Usage

### One-Command Pipeline (`qgen run`)
Ingests a PDF/Markdown/TXT chapter, builds a ConceptPack graph, plans slots, generates typed MCQs, runs the 4-gate QA engine, and exports outputs:

```bash
qgen run chapter.pdf \
  --provider openai_compat \
  --base-url https://openrouter.ai/api/v1 \
  --api-key "$API_KEY" \
  --model "your-model-id" \
  --blueprint default_exam \
  --count 20 \
  --max-cost-usd 2.00 \
  --out ./output
```

Using a `.env` file instead of flags:
```bash
qgen --env-file /path/to/.env run chapter.md --count 20 --out ./output
```

`qgen run` writes 5 files inside `--out`:
- `qa_questions.json` — compact JSON with `Q1. ... / A)-D) / Answer: X`
- `questions.json` — full MCQ bank + 4-gate `AuditReport` + telemetry
- `exam.md` — printable exam paper + separate answer key
- `anki.csv` — LMS/Anki flat CSV
- `agririse_questions.json` — AgriRise QuizBulkUploadSheet JSON array (`QuizQuestion` schema)

### Step-by-Step Resumable Workflow
Every stage checkpoints into SQLite (`--db`, defaults to `qgen.db`), so interrupted runs resume without regenerating finished slots:

```bash
# 1. Ingest (offline, no API key needed)
qgen --db bank.db ingest chapter.md --chapter-id bio_ch1

# 2. Extract ConceptPack knowledge graph
qgen --db bank.db --env-file .env analyze --chapter-id bio_ch1

# 3. Generate & verify MCQs (interruptible / resumable with --max-cost-usd)
qgen --db bank.db --env-file .env generate \
  --chapter-id bio_ch1 \
  --blueprint stem_rigorous \
  --count 30 \
  --max-cost-usd 2.00

# 4. Inspect saved chapters and counts anytime
qgen --db bank.db list

# 5. Retry only rejected slots (keeps accepted questions) or force a fresh run
qgen --db bank.db generate --chapter-id bio_ch1 --blueprint stem_rigorous --count 30 --retry-rejected

# 6. Export anytime (offline)
qgen --db bank.db export --chapter-id bio_ch1 --format qa-json --out ./qa.json
qgen --db bank.db export --chapter-id bio_ch1 --format qa --out ./qa.txt
qgen --db bank.db export --chapter-id bio_ch1 --format agririse --course-code "APB 211" --topic "Central Dogma" --out ./agririse_questions.json
```

Available `--blueprint` presets: `default_exam`, `stem_rigorous`, or path to any custom `.toml` blueprint.

---

## 4. Compact `qa-json` Output Format

`--format qa-json` outputs:
```json
{
  "chapter_id": "botany_01",
  "questions": [
    {
      "number": 1,
      "question": "Alcohol Dehydrogenase activity low in roots of?",
      "options": {
        "A": "Maize",
        "B": "Rice",
        "C": "Sugarcane",
        "D": "Barley"
      },
      "answer": "A",
      "formatted": "Q1. Alcohol Dehydrogenase activity low in roots of?\nA) Maize\nB) Rice\nC) Sugarcane\nD) Barley\nAnswer: A"
    }
  ],
  "telemetry": { "..." : "..." }
}
```

Use `--format qa` to export just the plain-text `formatted` blocks separated by blank lines.

---

## 5. MCP Server Usage (`qgen mcp`)

`qgen mcp` runs a newline-delimited JSON-RPC 2.0 MCP server over `stdin`/`stdout` (logs go strictly to `stderr`).

### Antigravity Setup (`~/.gemini/config/mcp_config.json`)
Edit `~/.gemini/config/mcp_config.json` with your own provider, base URL, API key, and model name:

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
        "MODEL_EMBED": "",
        "QGEN_DB_PATH": "/path/to/qgen.db"
      }
    }
  }
}
```

> Any MCP client (Claude Desktop, Cursor, etc.) uses the exact same `command: "qgen"`, `args: ["mcp"]`, and `env` block.

### Exposed MCP Tools
| Tool | Purpose | Required Args | Optional Args |
| --- | --- | --- | --- |
| `qgen_ingest` | Parse `.md`/`.txt`/`.pdf` into SQLite | `path` | `chapter_id`, `chapter`, `pages`, `provider`, `base_url`, `api_key`, `model` |
| `qgen_analyze` | Extract or import ConceptPack graph (returns chapter windows + schema if no API key set) | `chapter_id` | `concept_pack`, `provider`, `base_url`, `api_key`, `model` |
| `qgen_generate` | Generate + verify MCQs (default `count=30`; returns slot prompts if no API key set, or verifies `questions`) | `chapter_id` | `blueprint`, `count`, `questions`, `format`, `max_cost_usd`, `retry_rejected`, `force`, `provider`, `base_url`, `api_key`, `model`, `embed_model` |
| `qgen_run` | Full pipeline returning `qa-json` (supports `--chapter`/`--pages` & host-agent bundles) | `path` | `chapter_id`, `chapter`, `pages`, `blueprint`, `count`, `concept_pack`, `questions`, `max_cost_usd`, `retry_rejected`, `force`, `out_dir`, `format`, `provider`, `base_url`, `api_key`, `model`, `embed_model` |
| `qgen_export` | Export saved questions (`qa-json` default) | `chapter_id` | `format` (`qa-json`\|`qa`\|`json`\|`markdown`\|`csv`\|`agririse`), `out_path`, `course_code`, `topic`, `exam_type`, `difficulty` |
| `qgen_list` | List chapters & question counts in SQLite | — | — |

### PDF Chapter & Page Filtering + Host-Agent Mode
For multi-chapter textbook PDFs, target a specific chapter or page range directly:
```bash
qgen ingest textbook.pdf --chapter 11 --chapter-id ch11
qgen ingest textbook.pdf --pages 274-301 --chapter-id ch11
```
When running without an external `LLM_API_KEY` (e.g. from an AI assistant driving MCP), `qgen analyze --prepare` / `qgen generate --prepare` (or `qgen_analyze` / `qgen_generate` / `qgen_run` via MCP) return structured chapter windows and blueprint slots, and `--import-concepts` / `--import-questions` run Rhai math verification, deterministic critic hard-reject checks, lexical dedup, SQLite persistence, and export.

### Smoke-Testing MCP Over Stdio
```bash
printf '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}\n{"jsonrpc":"2.0","method":"notifications/initialized"}\n{"jsonrpc":"2.0","id":2,"method":"tools/list"}\n' | qgen mcp
```

---

## 6. Troubleshooting & Security Hygiene

- **API Key Hygiene:** Prefer `.env`, `~/.config/qgen/.env` (`chmod 600 ~/.config/qgen/.env`), or `mcp_config.json` (`chmod 600`) over `--api-key` on multi-user machines where shell history or `ps` exposes arguments.
- **HTTPS / SSRF Policy:** Remote API endpoints require `https://` (TLS 1.2+); `http://` is permitted only for loopback (`localhost`, `127.0.0.1`, `[::1]`).
- **`No model configured for tier ...`**: Set `LLM_MODEL` (or tier-specific `MODEL_FAST` / `MODEL_REASONING` / `MODEL_CRITIC`), pass `--model`, or fill `env` in `mcp_config.json`.
- **Scanned PDF fails OCR fallback**: Install Poppler (`brew install poppler` on macOS) so `pdftoppm` is on `PATH`, and configure a vision-capable `MODEL_FAST` / `LLM_MODEL`.
- **Interrupted due to `--max-cost-usd`**: Completed slots stay saved in SQLite; re-run the same command with a higher `--max-cost-usd` to resume from where it stopped.
