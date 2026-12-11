use std::sync::{Arc, Mutex};

use crate::error::{QgenError, Result};

#[derive(Debug, Default, Clone)]
pub struct TrackerSnapshot {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_cost_usd: f64,
}

#[derive(Debug, Clone)]
pub struct UsageTracker {
    max_cost_usd: Option<f64>,
    state: Arc<Mutex<TrackerSnapshot>>,
}

impl UsageTracker {
    pub fn new(max_cost_usd: Option<f64>) -> Self {
        Self {
            max_cost_usd,
            state: Arc::new(Mutex::new(TrackerSnapshot::default())),
        }
    }

    pub fn check_budget(&self) -> Result<()> {
        if let Some(limit) = self.max_cost_usd {
            let spent = self.snapshot().total_cost_usd;
            if spent >= limit {
                return Err(QgenError::CostLimitExceeded { spent, limit });
            }
        }
        Ok(())
    }

    pub fn record(&self, prompt_tokens: u64, completion_tokens: u64, cost_usd: f64) {
        if let Ok(mut guard) = self.state.lock() {
            guard.prompt_tokens = guard.prompt_tokens.saturating_add(prompt_tokens);
            guard.completion_tokens = guard.completion_tokens.saturating_add(completion_tokens);
            guard.total_cost_usd += cost_usd;
        }
    }

    pub fn snapshot(&self) -> TrackerSnapshot {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// Approximate USD pricing per 1M input/output tokens (unknown/local models return $0.00).
pub fn estimate_cost_usd(model: &str, prompt_tokens: u64, completion_tokens: u64) -> f64 {
    let m = model.to_ascii_lowercase();
    let (in_per_m, out_per_m) = if m.contains("gpt-4o-mini") {
        (0.15, 0.60)
    } else if m.contains("gpt-4o") {
        (2.50, 10.00)
    } else if m.contains("o3-mini") || m.contains("o1-mini") {
        (1.10, 4.40)
    } else if m.contains("gemini-2.5-flash") || m.contains("gemini-2.0-flash") {
        (0.15, 0.60)
    } else if m.contains("gemini-2.5-pro") || m.contains("gemini-1.5-pro") {
        (1.25, 10.00)
    } else if m.contains("deepseek-reasoner") {
        (0.55, 2.19)
    } else if m.contains("deepseek") {
        (0.27, 1.10)
    } else if m.contains("text-embedding-3-large") {
        (0.13, 0.0)
    } else if m.contains("text-embedding-3-small") || m.contains("text-embedding-004") {
        (0.02, 0.0)
    } else {
        (0.0, 0.0)
    };

    (prompt_tokens as f64 / 1_000_000.0) * in_per_m
        + (completion_tokens as f64 / 1_000_000.0) * out_per_m
}
