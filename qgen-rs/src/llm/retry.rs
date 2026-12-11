use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::RequestBuilder;
use serde::de::DeserializeOwned;
use tracing::warn;

use crate::error::{QgenError, Result};
use crate::security::truncate_chars;

const MAX_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;

pub(crate) async fn post_json_checked<T: DeserializeOwned, F>(
    max_attempts: usize,
    build_req: F,
) -> Result<T>
where
    F: Fn() -> RequestBuilder,
{
    send_with_retry(max_attempts, || async {
        let mut resp = build_req().send().await?;
        let status = resp.status().as_u16();
        let is_ok = resp.status().is_success();

        if let Some(len) = resp.content_length() {
            if len > MAX_HTTP_BODY_BYTES as u64 {
                return Err(QgenError::LlmApi {
                    status: 502,
                    message: format!("Response body ({len} bytes) exceeds 16 MB safety limit"),
                });
            }
        }

        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            if buf.len().saturating_add(chunk.len()) > MAX_HTTP_BODY_BYTES {
                return Err(QgenError::LlmApi {
                    status: 502,
                    message: "Streaming response exceeded 16 MB safety limit".to_string(),
                });
            }
            buf.extend_from_slice(&chunk);
        }

        if !is_ok {
            let msg = truncate_chars(&String::from_utf8_lossy(&buf), 1024);
            return Err(QgenError::LlmApi {
                status,
                message: msg,
            });
        }
        Ok(serde_json::from_slice::<T>(&buf)?)
    })
    .await
}

pub async fn send_with_retry<T, F, Fut>(max_attempts: usize, mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let attempts = max_attempts.max(1);
    let mut attempt = 0usize;

    loop {
        attempt += 1;
        match op().await {
            Ok(val) => return Ok(val),
            Err(err) if attempt < attempts && is_retryable(&err) => {
                let base_ms = 500_u64.saturating_mul(1_u64 << (attempt - 1).min(5));
                let jitter_ms = jitter_millis(base_ms / 2);
                let delay = Duration::from_millis(base_ms + jitter_ms);
                warn!(
                    attempt,
                    max_attempts = attempts,
                    delay_ms = delay.as_millis() as u64,
                    error = %err,
                    "Transient LLM failure; backing off before retry"
                );
                tokio::time::sleep(delay).await;
            }
            Err(err) => return Err(err),
        }
    }
}

fn is_retryable(err: &QgenError) -> bool {
    match err {
        QgenError::LlmApi { status, .. } => *status == 429 || (500..600).contains(status),
        QgenError::Http(e) => e.is_timeout() || e.is_connect() || e.is_request(),
        _ => false,
    }
}

fn jitter_millis(max_jitter_ms: u64) -> u64 {
    if max_jitter_ms == 0 {
        return 0;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    nanos % max_jitter_ms
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn post_json_checked_rejects_oversized_content_length() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await.unwrap();
            let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 33554432\r\n\r\n{}";
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let client = reqwest::Client::new();
        let url = format!("http://{addr}/test");
        let err = post_json_checked::<Value, _>(1, || client.post(&url))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("16 MB safety limit"));
        server.await.unwrap();
    }
}
