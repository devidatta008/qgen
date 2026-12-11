pub mod gemini;
pub mod openai_compat;
pub mod retry;
pub mod tracker;

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;
use schemars::{schema_for, JsonSchema};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::config::{AppConfig, ProviderKind, TierEndpoint};
use crate::error::{QgenError, Result};
use crate::llm::tracker::{estimate_cost_usd, UsageTracker};
use crate::security::{truncate_chars, validate_api_key, validate_base_url, validate_model_name};
use crate::storage::repo::UsageEntry;
use crate::storage::Db;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelTier {
    Fast,
    Reasoning,
    Critic,
    Embed,
}

impl ModelTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fast => "Fast",
            Self::Reasoning => "Reasoning",
            Self::Critic => "Critic",
            Self::Embed => "Embed",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone)]
pub struct LlmResponse<T> {
    pub data: T,
    pub usage: TokenUsage,
    pub model: String,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    async fn generate_structured<T: DeserializeOwned + JsonSchema>(
        &self,
        tier: ModelTier,
        system: &str,
        user: &str,
        temperature: f32,
    ) -> Result<LlmResponse<T>>;

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;

    fn has_embed_model(&self) -> bool {
        true
    }

    async fn ocr_images(&self, _png_pages: &[Vec<u8>]) -> Result<String> {
        Err(QgenError::Unsupported(
            "Vision OCR is not supported by this LLM provider".to_string(),
        ))
    }
}

#[async_trait]
pub trait VisionOcr: Send + Sync {
    async fn ocr_images(&self, png_pages: &[Vec<u8>]) -> Result<String>;
}

#[async_trait]
impl<T: LlmProvider + ?Sized> VisionOcr for T {
    async fn ocr_images(&self, png_pages: &[Vec<u8>]) -> Result<String> {
        LlmProvider::ocr_images(self, png_pages).await
    }
}

/// Routes requests per `ModelTier` to OpenAI-compatible or Gemini REST adapters, tracking cost & ledger usage.
pub struct RouterLlmProvider {
    client: reqwest::Client,
    config: AppConfig,
    tracker: UsageTracker,
    db: Option<Db>,
    chapter_id: String,
}

impl RouterLlmProvider {
    pub fn new(
        config: AppConfig,
        tracker: UsageTracker,
        db: Option<Db>,
        chapter_id: impl Into<String>,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(Self {
            client,
            config,
            tracker,
            db,
            chapter_id: chapter_id.into(),
        })
    }

    fn endpoint(&self, tier: ModelTier) -> &TierEndpoint {
        match tier {
            ModelTier::Fast => &self.config.fast,
            ModelTier::Reasoning => &self.config.reasoning,
            ModelTier::Critic => &self.config.critic,
            ModelTier::Embed => &self.config.embed,
        }
    }

    async fn record_usage(&self, tier: ModelTier, model: &str, usage: &TokenUsage) {
        self.tracker
            .record(usage.prompt_tokens, usage.completion_tokens, usage.cost_usd);
        if let Some(db) = &self.db {
            let _ = db
                .record_usage(UsageEntry {
                    chapter_id: self.chapter_id.clone(),
                    tier: tier.as_str().to_string(),
                    model: model.to_string(),
                    prompt_tokens: usage.prompt_tokens,
                    completion_tokens: usage.completion_tokens,
                    cost_usd: usage.cost_usd,
                })
                .await;
        }
    }
}

#[async_trait]
impl LlmProvider for RouterLlmProvider {
    async fn generate_structured<T: DeserializeOwned + JsonSchema>(
        &self,
        tier: ModelTier,
        system: &str,
        user: &str,
        temperature: f32,
    ) -> Result<LlmResponse<T>> {
        self.tracker.check_budget()?;
        let ep = self.endpoint(tier);
        ensure_endpoint_ready(tier, ep)?;

        let raw = match ep.provider {
            ProviderKind::OpenAiCompat => {
                let schema = schema_for_openai::<T>();
                openai_compat::chat_structured(
                    &self.client,
                    ep,
                    system,
                    user,
                    temperature,
                    schema_name::<T>(),
                    schema,
                )
                .await?
            }
            ProviderKind::Gemini => {
                let schema = schema_for_gemini::<T>();
                gemini::generate_structured(&self.client, ep, system, user, temperature, schema)
                    .await?
            }
        };

        let cost_usd = estimate_cost_usd(&ep.model, raw.prompt_tokens, raw.completion_tokens);
        let usage = TokenUsage {
            prompt_tokens: raw.prompt_tokens,
            completion_tokens: raw.completion_tokens,
            cost_usd,
        };
        self.record_usage(tier, &ep.model, &usage).await;

        let cleaned = strip_json_fences(&raw.raw_json);
        let data: T = serde_json::from_str(cleaned).map_err(|e| {
            QgenError::SchemaValidation(format!(
                "Failed to parse LLM JSON into {}: {e}\nRaw payload: {}",
                std::any::type_name::<T>(),
                truncate_chars(cleaned, 1024)
            ))
        })?;

        Ok(LlmResponse {
            data,
            usage,
            model: ep.model.clone(),
        })
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        self.tracker.check_budget()?;
        let ep = self.endpoint(ModelTier::Embed);
        ensure_endpoint_ready(ModelTier::Embed, ep)?;

        let (vectors, prompt_tokens) = match ep.provider {
            ProviderKind::OpenAiCompat => {
                openai_compat::embed_texts(&self.client, ep, texts).await?
            }
            ProviderKind::Gemini => gemini::embed_texts(&self.client, ep, texts).await?,
        };

        let cost_usd = estimate_cost_usd(&ep.model, prompt_tokens, 0);
        self.record_usage(
            ModelTier::Embed,
            &ep.model,
            &TokenUsage {
                prompt_tokens,
                completion_tokens: 0,
                cost_usd,
            },
        )
        .await;

        Ok(vectors)
    }

    fn has_embed_model(&self) -> bool {
        !self.config.embed.model.trim().is_empty()
    }

    async fn ocr_images(&self, png_pages: &[Vec<u8>]) -> Result<String> {
        if png_pages.is_empty() {
            return Ok(String::new());
        }
        self.tracker.check_budget()?;
        let ep = self.endpoint(ModelTier::Fast);
        ensure_endpoint_ready(ModelTier::Fast, ep)?;
        let raw = match ep.provider {
            ProviderKind::OpenAiCompat => {
                openai_compat::ocr_images(&self.client, ep, png_pages).await?
            }
            ProviderKind::Gemini => gemini::ocr_images(&self.client, ep, png_pages).await?,
        };
        let cost_usd = estimate_cost_usd(&ep.model, raw.prompt_tokens, raw.completion_tokens);
        self.record_usage(
            ModelTier::Fast,
            &ep.model,
            &TokenUsage {
                prompt_tokens: raw.prompt_tokens,
                completion_tokens: raw.completion_tokens,
                cost_usd,
            },
        )
        .await;
        Ok(raw.raw_json)
    }
}

pub(crate) struct RawLlmOutput {
    pub raw_json: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

fn schema_name<T>() -> String {
    let full = std::any::type_name::<T>();
    let base = full.rsplit("::").next().unwrap_or("OutputSchema");
    let sanitized: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    sanitized.chars().take(64).collect()
}

pub fn strip_json_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    let without_prefix = if let Some(rest) = trimmed.strip_prefix("```json") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("```") {
        rest
    } else {
        return trimmed;
    };
    without_prefix
        .trim_end()
        .strip_suffix("```")
        .unwrap_or(without_prefix)
        .trim()
}

/// Normalize `schemars` JSON schema for OpenAI `strict: true` (`additionalProperties: false`, all props required).
pub fn schema_for_openai<T: JsonSchema>() -> Value {
    let mut val = serde_json::to_value(schema_for!(T)).unwrap_or(Value::Null);
    sanitize_openai_node(&mut val);
    val
}

/// Normalize `schemars` JSON schema for Gemini `responseSchema` (inline `$ref`, `nullable: true`, strip unsupported keys).
pub fn schema_for_gemini<T: JsonSchema>() -> Value {
    let root = serde_json::to_value(schema_for!(T)).unwrap_or(Value::Null);
    let defs = root
        .get("definitions")
        .or_else(|| root.get("$defs"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let mut out = root.clone();
    let mut visiting = HashSet::new();
    sanitize_gemini_node(&mut out, &defs, &mut visiting);
    if let Some(obj) = out.as_object_mut() {
        obj.remove("definitions");
        obj.remove("$defs");
        obj.remove("$schema");
    }
    out
}

fn sanitize_openai_node(val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    obj.remove("$schema");
    obj.remove("format");

    // OpenAI strict mode forbids sibling keywords alongside `$ref`.
    if let Some(ref_val) = obj.get("$ref").cloned() {
        obj.clear();
        obj.insert("$ref".to_string(), ref_val);
        return;
    }

    if let Some(defs) = obj.get_mut("definitions").and_then(Value::as_object_mut) {
        for v in defs.values_mut() {
            sanitize_openai_node(v);
        }
    }
    if let Some(defs) = obj.get_mut("$defs").and_then(Value::as_object_mut) {
        for v in defs.values_mut() {
            sanitize_openai_node(v);
        }
    }

    let mut req: HashSet<String> = obj
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    if let Some(props) = obj.get_mut("properties").and_then(Value::as_object_mut) {
        for (k, prop_val) in props.iter_mut() {
            sanitize_openai_node(prop_val);
            if !req.contains(k) {
                make_openai_nullable(prop_val);
                req.insert(k.clone());
            }
        }

        let mut sorted_req: Vec<Value> = req.into_iter().map(Value::String).collect();
        sorted_req.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        obj.insert("required".to_string(), Value::Array(sorted_req));
        obj.insert("additionalProperties".to_string(), Value::Bool(false));
    } else if obj.get("type").and_then(Value::as_str) == Some("object") {
        obj.insert("additionalProperties".to_string(), Value::Bool(false));
    }

    if let Some(items) = obj.get_mut("items") {
        if let Some(arr) = items.as_array_mut() {
            for item in arr {
                sanitize_openai_node(item);
            }
        } else {
            sanitize_openai_node(items);
        }
    }
    for comb in ["anyOf", "oneOf", "allOf"] {
        if let Some(arr) = obj.get_mut(comb).and_then(Value::as_array_mut) {
            for branch in arr {
                sanitize_openai_node(branch);
            }
        }
    }
}

fn make_openai_nullable(val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if let Some(t) = obj.get_mut("type") {
        if let Some(s) = t.as_str() {
            if s != "null" {
                *t = Value::Array(vec![
                    Value::String(s.to_string()),
                    Value::String("null".into()),
                ]);
            }
        } else if let Some(arr) = t.as_array_mut() {
            if !arr.iter().any(|x| x.as_str() == Some("null")) {
                arr.push(Value::String("null".into()));
            }
        }
        return;
    }
    if !obj.contains_key("anyOf") {
        let orig = Value::Object(obj.clone());
        obj.clear();
        obj.insert(
            "anyOf".to_string(),
            Value::Array(vec![orig, serde_json::json!({ "type": "null" })]),
        );
    }
}

fn sanitize_gemini_node(
    val: &mut Value,
    defs: &Map<String, Value>,
    visiting: &mut HashSet<String>,
) {
    if let Some(ref_path) = val
        .as_object()
        .and_then(|o| o.get("$ref"))
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        if let Some(name) = ref_path
            .strip_prefix("#/definitions/")
            .or_else(|| ref_path.strip_prefix("#/$defs/"))
        {
            if !visiting.contains(name) {
                if let Some(target) = defs.get(name) {
                    visiting.insert(name.to_string());
                    *val = target.clone();
                    sanitize_gemini_node(val, defs, visiting);
                    visiting.remove(name);
                    return;
                }
            }
        }
    }

    let Some(obj) = val.as_object_mut() else {
        return;
    };

    for stripped in [
        "$schema",
        "title",
        "additionalProperties",
        "minItems",
        "maxItems",
        "minLength",
        "maxLength",
        "format",
    ] {
        obj.remove(stripped);
    }

    if let Some(Value::Array(types)) = obj.get("type").cloned() {
        let non_null: Vec<String> = types
            .iter()
            .filter_map(Value::as_str)
            .filter(|&s| s != "null")
            .map(str::to_string)
            .collect();
        let has_null = types.iter().any(|t| t.as_str() == Some("null"));
        if let Some(first) = non_null.first() {
            obj.insert("type".to_string(), Value::String(first.clone()));
            if has_null {
                obj.insert("nullable".to_string(), Value::Bool(true));
            }
        }
    }

    // Collapse nullable `anyOf: [T, {type: "null"}]` into `T` with `nullable: true`.
    if let Some(Value::Array(branches)) = obj.get("anyOf").cloned() {
        let non_null: Vec<Value> = branches
            .into_iter()
            .filter(|b| b.get("type").and_then(Value::as_str) != Some("null"))
            .collect();
        if non_null.len() == 1 {
            let mut single = non_null[0].clone();
            sanitize_gemini_node(&mut single, defs, visiting);
            if let Some(s_obj) = single.as_object() {
                obj.remove("anyOf");
                for (k, v) in s_obj {
                    obj.insert(k.clone(), v.clone());
                }
                obj.insert("nullable".to_string(), Value::Bool(true));
            }
        }
    }

    if let Some(props) = obj.get_mut("properties").and_then(Value::as_object_mut) {
        for v in props.values_mut() {
            sanitize_gemini_node(v, defs, visiting);
        }
    }
    if let Some(items) = obj.get_mut("items") {
        if let Some(arr) = items.as_array_mut() {
            if let Some(first) = arr.first().cloned() {
                *items = first;
                sanitize_gemini_node(items, defs, visiting);
            }
        } else {
            sanitize_gemini_node(items, defs, visiting);
        }
    }
    // Gemini responseSchema supports `anyOf` rather than `oneOf`.
    if let Some(one_of) = obj.remove("oneOf") {
        obj.insert("anyOf".to_string(), one_of);
    }

    for comb in ["anyOf", "allOf"] {
        if let Some(arr) = obj.get_mut(comb).and_then(Value::as_array_mut) {
            for branch in arr {
                sanitize_gemini_node(branch, defs, visiting);
            }
        }
    }
}

pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) & 0x3F] as char);
        out.push(TABLE[(triple >> 12) & 0x3F] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) & 0x3F] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[triple & 0x3F] as char
        } else {
            '='
        });
    }
    out
}

fn ensure_endpoint_ready(tier: ModelTier, ep: &TierEndpoint) -> Result<()> {
    if ep.base_url.trim().is_empty() {
        return Err(QgenError::Config(format!(
            "No base URL configured for tier {}. Set LLM_BASE_URL or --base-url.",
            tier.as_str()
        )));
    }
    validate_base_url(&ep.base_url)?;
    validate_api_key(&ep.api_key)?;
    if ep.model.trim().is_empty() {
        let tier_var = match tier {
            ModelTier::Fast => "MODEL_FAST (or LLM_MODEL / --model)",
            ModelTier::Reasoning => "MODEL_REASONING (or LLM_MODEL / --model)",
            ModelTier::Critic => "MODEL_CRITIC (or LLM_MODEL / --model)",
            ModelTier::Embed => "MODEL_EMBED (or --embed-model)",
        };
        return Err(QgenError::Config(format!(
            "No model configured for tier {}. Set {tier_var} in .env, CLI flags, or mcp_config.json.",
            tier.as_str()
        )));
    }
    validate_model_name(&ep.model)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schemas::knowledge::ConceptPack;
    use crate::schemas::question::McqItem;

    #[test]
    fn schema_normalizers_sanitize_for_openai_and_gemini() {
        let oai = schema_for_openai::<McqItem>();
        let serialized_oai = serde_json::to_string(&oai).unwrap();
        assert!(!serialized_oai.contains("\"$schema\""));
        assert!(!serialized_oai.contains("\"format\""));
        assert_eq!(oai.get("additionalProperties"), Some(&Value::Bool(false)));

        let gem = schema_for_gemini::<McqItem>();
        let serialized_gem = serde_json::to_string(&gem).unwrap();
        assert!(!serialized_gem.contains("\"$ref\""));
        assert!(!serialized_gem.contains("\"definitions\""));
        assert!(!serialized_gem.contains("\"$schema\""));
        assert!(!serialized_gem.contains("\"oneOf\""));
    }

    #[tokio::test]
    async fn empty_model_fails_fast_with_clear_config_error() {
        let cfg = AppConfig::from_lookup(|_| None).unwrap();
        let router = RouterLlmProvider::new(cfg, UsageTracker::new(None), None, "ch1").unwrap();
        assert!(!router.has_embed_model());

        let err = router
            .generate_structured::<ConceptPack>(ModelTier::Fast, "sys", "usr", 0.0)
            .await
            .unwrap_err();
        assert!(matches!(err, QgenError::Config(_)));
        assert!(err.to_string().contains("MODEL_FAST"));
    }
}
