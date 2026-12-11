use thiserror::Error;

pub type Result<T> = std::result::Result<T, QgenError>;

#[derive(Debug, Error)]
pub enum QgenError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite storage error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),

    #[error("HTTP transport error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("Template rendering error: {0}")]
    Template(#[from] minijinja::Error),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Document ingestion error: {0}")]
    Ingestion(String),

    #[error("LLM provider error ({status}): {message}")]
    LlmApi { status: u16, message: String },

    #[error("Schema or structural validation error: {0}")]
    SchemaValidation(String),

    #[error("Rhai sandbox error: {0}")]
    RhaiSandbox(String),

    #[error("Blueprint planning error: {0}")]
    Blueprint(String),

    #[error("Resource not found: {0}")]
    NotFound(String),

    #[error("Cost ceiling exceeded: spent ${spent:.4} >= limit ${limit:.4}")]
    CostLimitExceeded { spent: f64, limit: f64 },

    #[error("Unsupported operation: {0}")]
    Unsupported(String),
}
