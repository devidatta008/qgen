use std::fs::OpenOptions;
use std::io::Read;
use std::net::IpAddr;
use std::path::Path;

use reqwest::Url;

use crate::error::{QgenError, Result};

pub const MAX_CHAPTER_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PDF_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
pub const MAX_QUESTIONS_PER_RUN: usize = 500;

/// Validate a chapter identifier so it is safe in logs, paths, and SQLite keys.
pub fn validate_chapter_id(chapter_id: &str) -> Result<()> {
    let trimmed = chapter_id.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(QgenError::Config(
            "chapter_id must be 1..=128 characters".to_string(),
        ));
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(QgenError::Config(format!(
            "Invalid chapter_id '{chapter_id}': path traversal sequences are disallowed"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(QgenError::Config(format!(
            "Invalid chapter_id '{chapter_id}': allowed characters are [a-zA-Z0-9._-]"
        )));
    }
    Ok(())
}

/// Validate an API base URL against SSRF, credential leaks over plaintext HTTP, and userinfo.
pub fn validate_base_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(QgenError::Config(
            "API base URL must not be empty".to_string(),
        ));
    }
    let url = Url::parse(trimmed)
        .map_err(|e| QgenError::Config(format!("Invalid API base URL '{trimmed}': {e}")))?;

    if !url.username().is_empty() || url.password().is_some() {
        return Err(QgenError::Config(
            "API base URL must not embed credentials (username/password)".to_string(),
        ));
    }

    let host = url
        .host_str()
        .ok_or_else(|| QgenError::Config("API base URL must include a host".to_string()))?;
    let host_lower = host.trim_matches(['[', ']']).to_ascii_lowercase();

    if is_blocked_metadata_host(&host_lower) {
        return Err(QgenError::Config(format!(
            "Blocked cloud metadata or link-local host in base URL: '{host}'"
        )));
    }

    match url.scheme() {
        "https" => {}
        "http" => {
            if !is_loopback_host(&host_lower) {
                return Err(QgenError::Config(format!(
                    "Refusing plaintext HTTP base URL '{trimmed}' for non-loopback host '{host}'. Use HTTPS or localhost/127.0.0.1."
                )));
            }
        }
        other => {
            return Err(QgenError::Config(format!(
                "Unsupported URL scheme '{other}' in base URL (expected https or localhost http)"
            )));
        }
    }

    Ok(trimmed.to_string())
}

/// Validate model identifiers against URL path traversal / query injection (`?`, `#`, `..`, `\`).
pub fn validate_model_name(model: &str) -> Result<()> {
    let trimmed = model.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(QgenError::Config(
            "Model name must be 1..=256 characters".to_string(),
        ));
    }
    if trimmed.contains("..")
        || trimmed.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '?' | '#' | '\\' | '<' | '>' | '"' | '\'')
        })
    {
        return Err(QgenError::Config(format!(
            "Invalid characters in model name '{trimmed}'"
        )));
    }
    Ok(())
}

/// Reject control characters / CR / LF inside API keys to prevent HTTP header injection.
pub fn validate_api_key(key: &str) -> Result<()> {
    if key.chars().any(char::is_control) {
        return Err(QgenError::Config(
            "API key contains invalid control/newline characters".to_string(),
        ));
    }
    Ok(())
}

/// Reject relative parent traversal (`..`) in output paths.
pub fn validate_output_path(path: &Path) -> Result<()> {
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(QgenError::Config(format!(
            "Output path '{}' must not contain '..' parent traversal segments",
            path.display()
        )));
    }
    Ok(())
}

/// Refuse overwriting or opening a symlink directly at a write destination.
pub fn refuse_symlink_target(path: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(QgenError::Config(format!(
                "Refusing symlink destination path '{}'",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Validate optional USD cost ceiling is finite and non-negative.
pub fn validate_max_cost(cost: Option<f64>) -> Result<Option<f64>> {
    if let Some(c) = cost {
        if !c.is_finite() || c < 0.0 {
            return Err(QgenError::Config(
                "max_cost_usd must be finite and >= 0.0".to_string(),
            ));
        }
    }
    Ok(cost)
}

/// Read a regular file with an explicit upper byte limit (blocks device files, FIFOs, and OOM).
pub fn read_bounded_bytes(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(QgenError::Ingestion(format!(
            "Refusing non-regular file '{}'",
            path.display()
        )));
    }
    if meta.len() > max_bytes {
        return Err(QgenError::Ingestion(format!(
            "File '{}' ({} bytes) exceeds maximum allowed size ({max_bytes} bytes)",
            path.display(),
            meta.len()
        )));
    }
    let file = OpenOptions::new().read(true).open(path)?;
    let mut buf = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    let read_n = file.take(max_bytes + 1).read_to_end(&mut buf)?;
    if read_n as u64 > max_bytes {
        return Err(QgenError::Ingestion(format!(
            "File '{}' exceeded maximum allowed size ({max_bytes} bytes) while reading",
            path.display()
        )));
    }
    Ok(buf)
}

/// Neutralize dangerous ASCII control characters while preserving tabs/newlines.
pub fn strip_dangerous_control_chars(input: &str) -> String {
    input
        .chars()
        .filter(|&c| c == '\n' || c == '\r' || c == '\t' || !c.is_control())
        .collect()
}

/// Truncate strings safely along UTF-8 char boundaries for bounded log/error reporting.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("...[truncated]");
    }
    out
}

/// Set restrictive `0700` directory permissions on Unix (no-op on non-Unix).
pub fn set_private_dir_perms(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Set restrictive `0600` file permissions on Unix (no-op on non-Unix).
pub fn set_private_file_perms(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn is_loopback_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn is_blocked_metadata_host(host: &str) -> bool {
    if host == "metadata.google.internal" || host == "metadata" || host.ends_with(".internal") {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                let oct = v4.octets();
                // Block 169.254.0.0/16 link-local (AWS/GCP/Azure IMDS) and 100.64.0.0/10 CGNAT/Alibaba IMDS
                (oct[0] == 169 && oct[1] == 254)
                    || (oct[0] == 100 && (64..=127).contains(&oct[1]))
                    || v4.is_unspecified()
            }
            IpAddr::V6(v6) => {
                let segs = v6.segments();
                v6.is_unspecified()
                    || (segs[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                    || (segs[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local (includes fd00:ec2::254)
            }
        };
    }
    false
}
