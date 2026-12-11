use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::warn;

use crate::config::TierEndpoint;
use crate::error::{QgenError, Result};
use crate::llm::retry::post_json_checked;
use crate::llm::{encode_base64, RawLlmOutput};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(default)]
    usage_metadata: Option<GeminiUsage>,
}

#[derive(Deserialize)]
struct GeminiCandidate {
    content: GeminiContent,
}

#[derive(Deserialize)]
struct GeminiContent {
    parts: Vec<GeminiPart>,
}

#[derive(Deserialize)]
struct GeminiPart {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiUsage {
    #[serde(default)]
    prompt_token_count: u64,
    #[serde(default)]
    candidates_token_count: u64,
}

#[derive(Deserialize)]
struct GeminiBatchEmbedResponse {
    embeddings: Vec<GeminiEmbeddingValues>,
}

#[derive(Deserialize)]
struct GeminiEmbeddingValues {
    values: Vec<f32>,
}

pub(crate) async fn generate_structured(
    client: &Client,
    ep: &TierEndpoint,
    system: &str,
    user: &str,
    temperature: f32,
    schema: Value,
) -> Result<RawLlmOutput> {
    let url = format!(
        "{}/models/{}:generateContent",
        ep.base_url.trim_end_matches('/'),
        ep.model
    );
    let strict_body = json!({
        "systemInstruction": { "parts": [{ "text": system }] },
        "contents": [{ "role": "user", "parts": [{ "text": user }] }],
        "generationConfig": {
            "temperature": temperature,
            "responseMimeType": "application/json",
            "responseSchema": schema
        }
    });

    match send_generate_request(client, &url, ep, &strict_body).await {
        Ok(out) => Ok(out),
        Err(QgenError::LlmApi {
            status: 400,
            message,
        }) => {
            warn!(
                model = %ep.model,
                error = %message,
                "Gemini responseSchema rejected; falling back to JSON mimeType with embedded schema"
            );
            let sys_with_schema = format!(
                "{system}\n\nReturn ONLY a valid JSON object matching this schema:\n{}",
                serde_json::to_string(&schema)?
            );
            let fallback_body = json!({
                "systemInstruction": { "parts": [{ "text": sys_with_schema }] },
                "contents": [{ "role": "user", "parts": [{ "text": user }] }],
                "generationConfig": {
                    "temperature": temperature,
                    "responseMimeType": "application/json"
                }
            });
            send_generate_request(client, &url, ep, &fallback_body).await
        }
        Err(err) => Err(err),
    }
}

async fn send_generate_request(
    client: &Client,
    url: &str,
    ep: &TierEndpoint,
    body: &Value,
) -> Result<RawLlmOutput> {
    let parsed: GeminiResponse = post_json_checked(4, || {
        let mut req = client.post(url).json(body);
        if !ep.api_key.is_empty() {
            req = req.header("x-goog-api-key", &ep.api_key);
        }
        req
    })
    .await?;

    let text = parsed
        .candidates
        .into_iter()
        .next()
        .and_then(|c| c.content.parts.into_iter().next())
        .map(|p| p.text)
        .ok_or_else(|| QgenError::LlmApi {
            status: 502,
            message: "Gemini response contained no candidate text".to_string(),
        })?;
    let (pt, ct) = parsed
        .usage_metadata
        .map(|u| (u.prompt_token_count, u.candidates_token_count))
        .unwrap_or((0, 0));
    Ok(RawLlmOutput {
        raw_json: text,
        prompt_tokens: pt,
        completion_tokens: ct,
    })
}

pub(crate) async fn embed_texts(
    client: &Client,
    ep: &TierEndpoint,
    texts: &[String],
) -> Result<(Vec<Vec<f32>>, u64)> {
    let url = format!(
        "{}/models/{}:batchEmbedContents",
        ep.base_url.trim_end_matches('/'),
        ep.model
    );
    let model_name = format!("models/{}", ep.model);
    let requests: Vec<Value> = texts
        .iter()
        .map(|t| {
            json!({
                "model": model_name,
                "content": { "parts": [{ "text": t }] }
            })
        })
        .collect();
    let body = json!({ "requests": requests });

    let parsed: GeminiBatchEmbedResponse = post_json_checked(4, || {
        let mut req = client.post(&url).json(&body);
        if !ep.api_key.is_empty() {
            req = req.header("x-goog-api-key", &ep.api_key);
        }
        req
    })
    .await?;

    let approx_tokens: u64 = texts.iter().map(|t| (t.len() / 4).max(1) as u64).sum();
    Ok((
        parsed.embeddings.into_iter().map(|e| e.values).collect(),
        approx_tokens,
    ))
}

pub(crate) async fn ocr_images(
    client: &Client,
    ep: &TierEndpoint,
    png_pages: &[Vec<u8>],
) -> Result<RawLlmOutput> {
    let url = format!(
        "{}/models/{}:generateContent",
        ep.base_url.trim_end_matches('/'),
        ep.model
    );
    let mut parts = vec![json!({
        "text": "Transcribe all textbook pages faithfully to Markdown. Preserve headings (#, ##), tables as GitHub Markdown tables, and equations using LaTeX $...$ or $$...$$."
    })];
    for png in png_pages {
        parts.push(json!({
            "inlineData": {
                "mimeType": "image/png",
                "data": encode_base64(png)
            }
        }));
    }

    let body = json!({
        "contents": [{ "role": "user", "parts": parts }],
        "generationConfig": { "temperature": 0.0 }
    });

    send_generate_request(client, &url, ep, &body).await
}
