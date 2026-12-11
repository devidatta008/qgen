use std::fmt::Write as _;

use crate::export::format_payload_block;
use crate::schemas::audit::TelemetrySummary;
use crate::storage::repo::StoredQuestion;

pub fn render_markdown(
    chapter_id: &str,
    accepted: &[StoredQuestion],
    telemetry: &TelemetrySummary,
) -> String {
    let mut out = String::new();
    let _ = writeln!(&mut out, "# Exam Paper — {chapter_id}\n");

    for (idx, entry) in accepted.iter().enumerate() {
        let q = &entry.item;
        let _ = writeln!(
            &mut out,
            "### Question {} ({:?} | {:?} | {:?})\n",
            idx + 1,
            q.question_type,
            q.bloom_level,
            q.difficulty
        );
        let _ = writeln!(&mut out, "{}\n", q.stem);
        let payload = format_payload_block(q);
        if !payload.is_empty() {
            let _ = writeln!(&mut out, "{payload}\n");
        }
        for opt in &q.options {
            let _ = writeln!(&mut out, "- **{})** {}", opt.label, opt.text);
        }
        out.push('\n');
    }

    let _ = writeln!(&mut out, "---\n\n## Answer Key & Detailed Explanations\n");
    for (idx, entry) in accepted.iter().enumerate() {
        let q = &entry.item;
        let score = entry
            .audit
            .critic_score
            .as_ref()
            .map(|c| format!("{:.2}/10", c.weighted_average))
            .unwrap_or_else(|| "n/a".to_string());
        let _ = writeln!(
            &mut out,
            "### Q{}: Answer **{}** (Concepts: {} | Critic: {score})\n",
            idx + 1,
            q.correct_label,
            q.tested_concept_ids.join(", ")
        );
        let _ = writeln!(&mut out, "{}\n", q.detailed_explanation);
        for opt in q.options.iter().filter(|o| !o.is_correct) {
            if let Some(m) = &opt.distractor_misconception {
                let _ = writeln!(&mut out, "- **Distractor {}:** {m}", opt.label);
            }
        }
        out.push('\n');
    }

    let _ = writeln!(&mut out, "---\n\n## Telemetry Summary\n");
    let _ = writeln!(
        &mut out,
        "- **Total Attempted:** {}",
        telemetry.total_attempted
    );
    let _ = writeln!(&mut out, "- **Accepted:** {}", telemetry.accepted);
    let _ = writeln!(
        &mut out,
        "- **Acceptance Rate:** {:.1}%",
        telemetry.acceptance_rate * 100.0
    );
    let _ = writeln!(
        &mut out,
        "- **Rejections:** Math={}, BlindSolve={}, Critic={}, Duplicate={}",
        telemetry.rejected_math,
        telemetry.rejected_blind_solve,
        telemetry.rejected_critic,
        telemetry.rejected_duplicate
    );
    let _ = writeln!(
        &mut out,
        "- **Tokens:** prompt={}, completion={}",
        telemetry.total_prompt_tokens, telemetry.total_completion_tokens
    );
    let _ = writeln!(
        &mut out,
        "- **Total Cost (USD):** ${:.4}",
        telemetry.total_cost_usd
    );
    if let Some(cpa) = telemetry.cost_per_accepted_usd {
        let _ = writeln!(&mut out, "- **Cost per Accepted Question:** ${cpa:.4}");
    }

    out
}
