use std::sync::OnceLock;

use regex::Regex;
use rhai::{Array, Dynamic, Engine, Map};

use crate::schemas::audit::MathCheckResult;
use crate::schemas::question::{McqItem, QuestionPayload};

pub fn verify_item_math(item: &McqItem) -> MathCheckResult {
    let script = match &item.payload {
        QuestionPayload::Numerical {
            rhai_verification_script,
            ..
        } => Some(rhai_verification_script.as_str()),
        QuestionPayload::DataBased {
            rhai_verification_script,
            ..
        } => rhai_verification_script.as_deref(),
        _ => None,
    };

    let Some(script) = script else {
        return MathCheckResult {
            passed: true,
            computed_value: None,
            error: None,
        };
    };

    if script.trim().is_empty() {
        return MathCheckResult {
            passed: false,
            computed_value: None,
            error: Some("Missing rhai_verification_script for quantitative question".to_string()),
        };
    }

    let Some(correct_opt) = item.correct_option() else {
        return MathCheckResult {
            passed: false,
            computed_value: None,
            error: Some(format!(
                "No option matches correct_label '{}'",
                item.correct_label
            )),
        };
    };

    verify_script_against_option(script, &correct_opt.text)
}

pub fn verify_script_against_option(script: &str, correct_option_text: &str) -> MathCheckResult {
    let (answer, distractors) = match execute_rhai_math(script) {
        Ok(v) => v,
        Err(err) => {
            return MathCheckResult {
                passed: false,
                computed_value: None,
                error: Some(err),
            };
        }
    };

    if !answer.is_finite() {
        return MathCheckResult {
            passed: false,
            computed_value: Some(answer),
            error: Some("Rhai computed answer is NaN or infinite".to_string()),
        };
    }
    for (idx, d) in distractors.iter().enumerate() {
        if !d.is_finite() {
            return MathCheckResult {
                passed: false,
                computed_value: Some(answer),
                error: Some(format!("Rhai distractor[{idx}] is NaN or infinite")),
            };
        }
    }

    let option_val = match parse_numeric_from_option(correct_option_text) {
        Ok(v) => v,
        Err(err) => {
            return MathCheckResult {
                passed: false,
                computed_value: Some(answer),
                error: Some(err),
            };
        }
    };

    let matches_option = if answer.abs() < 1e-9 {
        (answer - option_val).abs() <= 1e-6
    } else {
        ((answer - option_val) / answer).abs() <= 1e-3
    };

    if !matches_option {
        return MathCheckResult {
            passed: false,
            computed_value: Some(answer),
            error: Some(format!(
                "Computed answer {answer} differs from option value {option_val} ('{correct_option_text}') beyond 1e-3 relative tolerance"
            )),
        };
    }

    let all_vals = [answer, distractors[0], distractors[1], distractors[2]];
    for i in 0..all_vals.len() {
        for j in (i + 1)..all_vals.len() {
            let denom = all_vals[i].abs().max(all_vals[j].abs());
            let distinct = if denom < 1e-12 {
                false
            } else {
                (all_vals[i] - all_vals[j]).abs() / denom > 1e-2
            };
            if !distinct {
                return MathCheckResult {
                    passed: false,
                    computed_value: Some(answer),
                    error: Some(format!(
                        "Non-distinct option/distractor values detected: {} vs {} (<= 1e-2 relative separation)",
                        all_vals[i], all_vals[j]
                    )),
                };
            }
        }
    }

    MathCheckResult {
        passed: true,
        computed_value: Some(answer),
        error: None,
    }
}

const MAX_RHAI_SCRIPT_BYTES: usize = 16 * 1024;

pub fn execute_rhai_math(script: &str) -> Result<(f64, [f64; 3]), String> {
    if script.len() > MAX_RHAI_SCRIPT_BYTES {
        return Err(format!(
            "Rhai script ({} bytes) exceeds maximum allowed size ({MAX_RHAI_SCRIPT_BYTES} bytes)",
            script.len()
        ));
    }

    let mut engine = Engine::new();
    engine.set_max_operations(10_000);
    engine.set_max_call_levels(16);
    engine.set_max_string_size(4096);
    engine.set_max_array_size(256);
    engine.set_max_map_size(64);
    engine.set_max_expr_depths(32, 32);
    engine.disable_symbol("eval");
    engine.on_print(|_| {});
    engine.on_debug(|_, _, _| {});

    let result: Map = engine
        .eval::<Map>(script)
        .map_err(|e| format!("Rhai execution error: {e}"))?;

    let ans_dyn = result
        .get("answer")
        .ok_or_else(|| "Rhai map missing required 'answer' key".to_string())?;
    let answer = dynamic_to_f64(ans_dyn)
        .ok_or_else(|| "Rhai 'answer' must be a numeric INT or FLOAT".to_string())?;

    let dist_dyn = result
        .get("distractors")
        .ok_or_else(|| "Rhai map missing required 'distractors' key".to_string())?;
    let dist_arr = dist_dyn
        .clone()
        .try_cast::<Array>()
        .ok_or_else(|| "Rhai 'distractors' must be an array of 3 numbers".to_string())?;

    if dist_arr.len() != 3 {
        return Err(format!(
            "Rhai 'distractors' must contain exactly 3 items, found {}",
            dist_arr.len()
        ));
    }

    let mut d = [0.0_f64; 3];
    for (i, item) in dist_arr.iter().enumerate() {
        d[i] = dynamic_to_f64(item)
            .ok_or_else(|| format!("Rhai distractor[{i}] must be a numeric INT or FLOAT"))?;
    }

    Ok((answer, d))
}

fn dynamic_to_f64(val: &Dynamic) -> Option<f64> {
    if let Ok(f) = val.as_float() {
        Some(f)
    } else if let Ok(i) = val.as_int() {
        Some(i as f64)
    } else {
        None
    }
}

/// Extract leading numeric literal from an option string, supporting commas, scientific notation, and LaTeX `a \times 10^{n}`.
pub fn parse_numeric_from_option(text: &str) -> Result<f64, String> {
    static SCI_TIMES_RE: OnceLock<Regex> = OnceLock::new();
    static POW10_RE: OnceLock<Regex> = OnceLock::new();
    static PLAIN_NUM_RE: OnceLock<Regex> = OnceLock::new();

    let cleaned = text.replace(',', "");

    let sci_re = SCI_TIMES_RE.get_or_init(|| {
        Regex::new(r"([+-]?\d+(?:\.\d+)?)\s*(?:\\times|×|\*)\s*10\^\{?([+-]?\d+)\}?").unwrap()
    });
    if let Some(caps) = sci_re.captures(&cleaned) {
        let mantissa: f64 = caps[1]
            .parse()
            .map_err(|e| format!("Invalid mantissa in '{text}': {e}"))?;
        let exp: i32 = caps[2]
            .parse()
            .map_err(|e| format!("Invalid exponent in '{text}': {e}"))?;
        return Ok(mantissa * 10_f64.powi(exp));
    }

    let pow10_re = POW10_RE.get_or_init(|| Regex::new(r"([+-])?\s*10\^\{?([+-]?\d+)\}?").unwrap());
    if let Some(caps) = pow10_re.captures(&cleaned) {
        let sign = if caps.get(1).map(|m| m.as_str()) == Some("-") {
            -1.0
        } else {
            1.0
        };
        let exp: i32 = caps[2]
            .parse()
            .map_err(|e| format!("Invalid power-of-10 exponent in '{text}': {e}"))?;
        return Ok(sign * 10_f64.powi(exp));
    }

    let num_re = PLAIN_NUM_RE
        .get_or_init(|| Regex::new(r"([+-]?(?:\d+\.\d+|\d+|\.\d+)(?:[eE][+-]?\d+)?)").unwrap());
    if let Some(m) = num_re.find(&cleaned) {
        return m
            .as_str()
            .parse::<f64>()
            .map_err(|e| format!("Failed parsing float from '{text}': {e}"));
    }

    Err(format!(
        "Could not parse any numeric value from correct option '{text}'"
    ))
}
