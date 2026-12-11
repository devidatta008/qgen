use std::fmt::Write as _;

use minijinja::{context, Environment};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::llm::{LlmProvider, ModelTier};
use crate::schemas::audit::BlindSolveResult;
use crate::schemas::question::{McqItem, QuestionPayload};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct BlindSolveWire {
    chosen_label: char,
    confidence: f32,
    ambiguity_flag: bool,
    reasoning: String,
}

#[derive(Serialize)]
struct SanitizedOption {
    label: char,
    text: String,
}

/// Gate 2: Independently solve the item with answer key, distractors, explanation, and Rhai script stripped.
pub async fn solve_blind<L: LlmProvider + ?Sized>(
    env: &Environment<'_>,
    llm: &L,
    item: &McqItem,
) -> Result<BlindSolveResult> {
    let tmpl = env.get_template("qa_blind_solver.j2")?;

    let options: Vec<SanitizedOption> = item
        .options
        .iter()
        .map(|o| SanitizedOption {
            label: o.label,
            text: o.text.clone(),
        })
        .collect();

    let payload_text = format_sanitized_payload(&item.payload);
    let user_prompt = tmpl.render(context!(
        question_type => format!("{:?}", item.question_type),
        stem => &item.stem,
        payload_text => payload_text,
        options => options,
    ))?;

    let resp = llm
        .generate_structured::<BlindSolveWire>(
            ModelTier::Critic,
            "You are an independent STEM exam solver. Output strictly valid JSON.",
            &user_prompt,
            0.0,
        )
        .await?;

    let chosen = resp.data.chosen_label.to_ascii_uppercase();
    let agrees = chosen == item.correct_label.to_ascii_uppercase();

    Ok(BlindSolveResult {
        chosen_label: chosen,
        confidence: resp.data.confidence.clamp(0.0, 1.0),
        agrees_with_key: agrees,
        ambiguity_flag: resp.data.ambiguity_flag,
        reasoning: resp.data.reasoning,
    })
}

fn format_sanitized_payload(payload: &QuestionPayload) -> String {
    let mut out = String::new();
    match payload {
        QuestionPayload::Numerical {
            given_data,
            expected_unit,
            ..
        } => {
            if !given_data.is_empty() {
                let _ = writeln!(&mut out, "Given Data: {}", given_data.join("; "));
            }
            let _ = writeln!(&mut out, "Expected Unit: {expected_unit}");
        }
        QuestionPayload::DataBased { table_markdown, .. } => {
            let _ = writeln!(&mut out, "Data Table:\n{table_markdown}");
        }
        QuestionPayload::AssertionReason { assertion, reason } => {
            let _ = writeln!(&mut out, "Assertion (A): {assertion}");
            let _ = writeln!(&mut out, "Reason (R): {reason}");
        }
        QuestionPayload::StatementBased { statements } => {
            let _ = writeln!(&mut out, "Statements:");
            for s in statements {
                let _ = writeln!(&mut out, "- {s}");
            }
        }
        QuestionPayload::MatchFollowing { list_a, list_b } => {
            let _ = writeln!(&mut out, "List A:\n{}", list_a.join("\n"));
            let _ = writeln!(&mut out, "List B:\n{}", list_b.join("\n"));
        }
        QuestionPayload::ConceptualCase { scenario } => {
            if let Some(sc) = scenario {
                let _ = writeln!(&mut out, "Scenario:\n{sc}");
            }
        }
    }
    out
}
