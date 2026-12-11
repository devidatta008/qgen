use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::warn;

use crate::config::TierEndpoint;
use crate::error::{QgenError, Result};
use crate::llm::retry::post_json_checked;
use crate::llm::{encode_base64, RawLlmOutput};

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
    #[serde(default)]
    usage: Option<OpenAiUsage>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatMessage,
}

#[derive(Deserialize)]
struct ChatMessage {
    content: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

#[derive(Deserialize)]
struct EmbedResponse {
    data: Vec<EmbedItem>,
    #[serde(default)]
    usage: Option<OpenAiUsage>,
}

#[derive(Deserialize)]
struct EmbedItem {
    embedding: Vec<f32>,
}

pub(crate) async fn chat_structured(
    client: &Client,
    ep: &TierEndpoint,
    system: &str,
    user: &str,
    temperature: f32,
    schema_name: String,
    schema: Value,
) -> Result<RawLlmOutput> {
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let strict_body = json!({
        "model": ep.model,
        "temperature": temperature,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user }
        ],
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": schema_name,
                "strict": true,
                "schema": schema
            }
        }
    });

    match send_chat_request(client, &url, ep, &strict_body).await {
        Ok(out) => Ok(out),
        Err(QgenError::LlmApi {
            status: 400 | 422,
            message,
        }) => {
            warn!(
                model = %ep.model,
                error = %message,
                "Strict json_schema rejected by provider; falling back to json_object with embedded schema"
            );
            let sys_with_schema = format!(
                "{system}\n\nReturn ONLY a valid JSON object strictly matching this JSON Schema:\n{}",
                serde_json::to_string(&schema)?
            );
            let fallback_body = json!({
                "model": ep.model,
                "temperature": temperature,
                "messages": [
                    { "role": "system", "content": sys_with_schema },
                    { "role": "user", "content": user }
                ],
                "response_format": { "type": "json_object" }
            });
            send_chat_request(client, &url, ep, &fallback_body).await
        }
        Err(err) => Err(err),
    }
}

async fn send_chat_request(
    client: &Client,
    url: &str,
    ep: &TierEndpoint,
    body: &Value,
) -> Result<RawLlmOutput> {
    let parsed: ChatResponse = post_json_checked(4, || {
        let mut req = client.post(url).json(body);
        if !ep.api_key.is_empty() {
            req = req.bearer_auth(&ep.api_key);
        }
        req
    })
    .await?;

    let content = parsed
        .choices
        .into_iter()
        .next()
        .and_then(|c| c.message.content)
        .ok_or_else(|| QgenError::LlmApi {
            status: 502,
            message: "OpenAI-compatible response contained no message content".to_string(),
        })?;
    let (pt, ct) = parsed
        .usage
        .map(|u| (u.prompt_tokens, u.completion_tokens))
        .unwrap_or((0, 0));
    Ok(RawLlmOutput {
        raw_json: content,
        prompt_tokens: pt,
        completion_tokens: ct,
    })
}

pub(crate) async fn embed_texts(
    client: &Client,
    ep: &TierEndpoint,
    texts: &[String],
) -> Result<(Vec<Vec<f32>>, u64)> {
    let url = format!("{}/embeddings", ep.base_url.trim_end_matches('/'));
    let body = json!({
        "model": ep.model,
        "input": texts
    });

    let parsed: EmbedResponse = post_json_checked(4, || {
        let mut req = client.post(&url).json(&body);
        if !ep.api_key.is_empty() {
            req = req.bearer_auth(&ep.api_key);
        }
        req
    })
    .await?;

    let vectors = parsed.data.into_iter().map(|d| d.embedding).collect();
    let prompt_tokens = parsed.usage.map(|u| u.prompt_tokens).unwrap_or(0);
    Ok((vectors, prompt_tokens))
}

pub(crate) async fn ocr_images(
    client: &Client,
    ep: &TierEndpoint,
    png_pages: &[Vec<u8>],
) -> Result<RawLlmOutput> {
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let mut parts = vec![json!({
        "type": "text",
        "text": "Transcribe all textbook pages faithfully to Markdown. Preserve headings (#, ##), tables as GitHub Markdown tables, and equations using LaTeX $...$ or $$...$$."
    })];
    for png in png_pages {
        let b64 = encode_base64(png);
        parts.push(json!({
            "type": "image_url",
            "image_url": { "url": format!("data:image/png;base64,{b64}") }
        }));
    }

    let body = json!({
        "model": ep.model,
        "temperature": 0.0,
        "messages": [{ "role": "user", "content": parts }]
    });

    send_chat_request(client, &url, ep, &body).await
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::config::ProviderKind;

    #[tokio::test]
    async fn chat_structured_falls_back_to_json_object_when_json_schema_returns_400() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap();
                let req_txt = String::from_utf8_lossy(&buf[..n]);

                let resp = if attempt == 0 {
                    assert!(req_txt.contains("json_schema"));
                    let body = "{\"error\":\"json_schema is not supported\"}";
                    format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    assert!(req_txt.contains("json_object"));
                    let body = r#"{"choices":[{"message":{"content":"{\"ok\":true}"}}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let ep = TierEndpoint {
            provider: ProviderKind::OpenAiCompat,
            base_url: format!("http://{addr}/v1"),
            api_key: "k".into(),
            model: "custom-model".into(),
        };
        let out = chat_structured(
            &Client::new(),
            &ep,
            "sys",
            "usr",
            0.0,
            "Test".into(),
            json!({"type": "object"}),
        )
        .await
        .unwrap();

        assert_eq!(out.raw_json, "{\"ok\":true}");
        assert_eq!(out.prompt_tokens, 10);
        server.await.unwrap();
    }
}
