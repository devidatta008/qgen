use std::env;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{QgenError, Result};
use crate::security::{validate_api_key, validate_base_url, validate_model_name};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OpenAiCompat,
    Gemini,
}

impl ProviderKind {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai_compat" | "openai-compat" => Ok(Self::OpenAiCompat),
            "gemini" | "google" => Ok(Self::Gemini),
            other => Err(QgenError::Config(format!(
                "Unknown LLM provider '{other}'. Expected 'openai_compat' or 'gemini'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RuntimeOverrides {
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
    pub embed_model: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TierEndpoint {
    pub provider: ProviderKind,
    pub base_url: String,
    #[serde(skip_serializing, default)]
    pub api_key: String,
    pub model: String,
}

impl fmt::Debug for TierEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = if self.api_key.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        f.debug_struct("TierEndpoint")
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("api_key", &redacted)
            .field("model", &self.model)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub fast: TierEndpoint,
    pub reasoning: TierEndpoint,
    pub critic: TierEndpoint,
    pub embed: TierEndpoint,
    pub db_path: PathBuf,
    pub prompts_dir: PathBuf,
    pub max_concurrency: usize,
    pub max_cost_usd: Option<f64>,
}

impl AppConfig {
    /// Load configuration from `.env` (if present) and process environment variables.
    pub fn from_env() -> Result<Self> {
        Self::from_env_file(None)
    }

    /// Load configuration from an explicit `.env` file path (or default `.env`) plus process env.
    pub fn from_env_file(env_path: Option<&Path>) -> Result<Self> {
        match env_path {
            Some(path) => {
                dotenvy::from_path(path).map_err(|e| {
                    QgenError::Config(format!("Failed loading env file '{}': {e}", path.display()))
                })?;
            }
            None => {
                let _ = dotenvy::dotenv();
                if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
                    let global_env = home.join(".config").join("qgen").join(".env");
                    if global_env.exists() {
                        let _ = dotenvy::from_path(&global_env);
                    }
                }
            }
        }
        Self::from_lookup(|k| env::var(k).ok())
    }

    /// Build configuration from an arbitrary env lookup closure (keeps tests deterministic).
    pub fn from_lookup<F: Fn(&str) -> Option<String>>(lookup: F) -> Result<Self> {
        let get_trimmed = |k: &str| {
            lookup(k)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };

        let default_provider = ProviderKind::parse(
            get_trimmed("LLM_PROVIDER")
                .as_deref()
                .unwrap_or("openai_compat"),
        )?;
        let default_base_url = default_base_url_for(default_provider, get_trimmed("LLM_BASE_URL"));
        let default_key = resolve_api_key(default_provider, None, &get_trimmed);

        let shared_model = get_trimmed("LLM_MODEL").unwrap_or_default();
        let fast_model = get_trimmed("MODEL_FAST").unwrap_or_else(|| shared_model.clone());
        let reasoning_model =
            get_trimmed("MODEL_REASONING").unwrap_or_else(|| shared_model.clone());

        let critic_provider = match get_trimmed("CRITIC_PROVIDER") {
            Some(v) => ProviderKind::parse(&v)?,
            None => default_provider,
        };
        let critic_base_url = default_base_url_for(
            critic_provider,
            get_trimmed("CRITIC_BASE_URL").or_else(|| {
                (critic_provider == default_provider).then(|| default_base_url.clone())
            }),
        );
        let critic_key =
            resolve_api_key(critic_provider, get_trimmed("CRITIC_API_KEY"), &get_trimmed);
        let critic_model = get_trimmed("MODEL_CRITIC").unwrap_or_else(|| shared_model.clone());
        let embed_model = get_trimmed("MODEL_EMBED").unwrap_or_default();

        let max_concurrency = get_trimmed("QGEN_MAX_CONCURRENCY")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(5)
            .max(1);

        let db_path =
            PathBuf::from(get_trimmed("QGEN_DB_PATH").unwrap_or_else(|| "qgen.db".into()));
        let prompts_dir = PathBuf::from(
            get_trimmed("QGEN_PROMPTS_DIR").unwrap_or_else(|| "configs/prompts".into()),
        );

        Ok(Self {
            fast: TierEndpoint {
                provider: default_provider,
                base_url: default_base_url.clone(),
                api_key: default_key.clone(),
                model: fast_model,
            },
            reasoning: TierEndpoint {
                provider: default_provider,
                base_url: default_base_url.clone(),
                api_key: default_key.clone(),
                model: reasoning_model,
            },
            critic: TierEndpoint {
                provider: critic_provider,
                base_url: critic_base_url,
                api_key: critic_key,
                model: critic_model,
            },
            embed: TierEndpoint {
                provider: default_provider,
                base_url: default_base_url,
                api_key: default_key,
                model: embed_model,
            },
            db_path,
            prompts_dir,
            max_concurrency,
            max_cost_usd: None,
        })
    }

    /// Apply explicit CLI or MCP per-call overrides without locking into any hardcoded vendor model.
    /// Clears preconfigured `api_key` if `base_url` or `provider` is redirected without supplying a matching `api_key`.
    pub fn apply_overrides(&mut self, ov: &RuntimeOverrides) -> Result<()> {
        let has_override_key = ov
            .api_key
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());

        if let Some(raw_prov) = ov
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let prov = ProviderKind::parse(raw_prov)?;
            for ep in [
                &mut self.fast,
                &mut self.reasoning,
                &mut self.critic,
                &mut self.embed,
            ] {
                if ep.provider != prov {
                    ep.provider = prov;
                    if !has_override_key {
                        ep.api_key.clear();
                    }
                    if ov.base_url.is_none() {
                        ep.base_url = default_base_url_for(prov, None);
                    }
                }
            }
        }
        if let Some(url) = ov
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let clean = validate_base_url(url)?;
            for ep in [
                &mut self.fast,
                &mut self.reasoning,
                &mut self.critic,
                &mut self.embed,
            ] {
                if ep.base_url != clean {
                    if !has_override_key {
                        ep.api_key.clear();
                    }
                    ep.base_url = clean.clone();
                }
            }
        }
        if let Some(key) = ov
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_api_key(key)?;
            for ep in [
                &mut self.fast,
                &mut self.reasoning,
                &mut self.critic,
                &mut self.embed,
            ] {
                ep.api_key = key.to_string();
            }
        }
        if let Some(model) = ov.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            validate_model_name(model)?;
            for ep in [&mut self.fast, &mut self.reasoning, &mut self.critic] {
                ep.model = model.to_string();
            }
        }
        if let Some(em) = ov
            .embed_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_model_name(em)?;
            self.embed.model = em.to_string();
        }
        Ok(())
    }

    /// Minimal config for offline commands (`ingest`, `export`) and tests.
    pub fn offline(db_path: PathBuf) -> Self {
        let endpoint = TierEndpoint {
            provider: ProviderKind::OpenAiCompat,
            base_url: "http://localhost:11434/v1".to_string(),
            api_key: String::new(),
            model: "offline".to_string(),
        };
        Self {
            fast: endpoint.clone(),
            reasoning: endpoint.clone(),
            critic: endpoint.clone(),
            embed: endpoint,
            db_path,
            prompts_dir: PathBuf::from("configs/prompts"),
            max_concurrency: 5,
            max_cost_usd: None,
        }
    }
}

fn default_base_url_for(provider: ProviderKind, explicit: Option<String>) -> String {
    explicit
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| match provider {
            ProviderKind::OpenAiCompat => "https://api.openai.com/v1".to_string(),
            ProviderKind::Gemini => "https://generativelanguage.googleapis.com/v1beta".to_string(),
        })
}

fn resolve_api_key<F: Fn(&str) -> Option<String>>(
    provider: ProviderKind,
    override_key: Option<String>,
    get_trimmed: &F,
) -> String {
    if let Some(k) = override_key {
        return k;
    }
    match provider {
        ProviderKind::Gemini => get_trimmed("GEMINI_API_KEY")
            .or_else(|| get_trimmed("LLM_API_KEY"))
            .unwrap_or_default(),
        ProviderKind::OpenAiCompat => get_trimmed("LLM_API_KEY").unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn no_hardcoded_models_are_injected_when_env_is_empty() {
        let cfg = AppConfig::from_lookup(|_| None).unwrap();
        assert!(cfg.fast.model.is_empty());
        assert!(cfg.reasoning.model.is_empty());
        assert!(cfg.critic.model.is_empty());
        assert!(cfg.embed.model.is_empty());
    }

    #[test]
    fn shared_llm_model_and_runtime_overrides_work_for_any_provider() {
        let map: HashMap<&str, &str> = [
            ("LLM_PROVIDER", "openai_compat"),
            ("LLM_BASE_URL", "https://openrouter.ai/api/v1"),
            ("LLM_API_KEY", "or-key"),
            ("LLM_MODEL", "anthropic/claude-sonnet-4"),
        ]
        .into_iter()
        .collect();

        let mut cfg = AppConfig::from_lookup(|k| map.get(k).map(|v| (*v).to_string())).unwrap();
        assert_eq!(cfg.fast.model, "anthropic/claude-sonnet-4");
        assert_eq!(cfg.reasoning.model, "anthropic/claude-sonnet-4");
        assert_eq!(cfg.critic.model, "anthropic/claude-sonnet-4");
        assert!(cfg.embed.model.is_empty());
        assert_eq!(cfg.fast.base_url, "https://openrouter.ai/api/v1");

        cfg.apply_overrides(&RuntimeOverrides {
            provider: Some("gemini".into()),
            base_url: None,
            api_key: Some("gem-key".into()),
            model: Some("custom-gemini-model".into()),
            embed_model: Some("custom-embed-model".into()),
        })
        .unwrap();

        assert_eq!(cfg.reasoning.provider, ProviderKind::Gemini);
        assert_eq!(
            cfg.reasoning.base_url,
            "https://generativelanguage.googleapis.com/v1beta"
        );
        assert_eq!(cfg.reasoning.model, "custom-gemini-model");
        assert_eq!(cfg.embed.model, "custom-embed-model");
    }
}
