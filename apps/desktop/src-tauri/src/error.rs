use thiserror::Error;

#[derive(Error, Debug)]
pub enum PostGateError {
    #[error("Proxy error: {0}")]
    Proxy(String),

    /// The upstream server did not answer within `timeout://`.
    #[error("Upstream request timed out after {0} ms")]
    UpstreamTimeout(u64),

    #[error("Certificate error: {0}")]
    Certificate(String),

    #[error("Rule parse error: {0}")]
    RuleParse(String),

    #[error("Storage error: {0}")]
    Storage(String),

    #[error("Plugin error: {0}")]
    Plugin(String),

    #[error("Update error: {0}")]
    Update(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Invalid state: {0}")]
    InvalidState(String),

    #[error("Not found: {0}")]
    NotFound(String),
}

// Implement Serialize for Tauri command return type
impl serde::Serialize for PostGateError {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

/// Describe an error together with its causes. hyper reports connection failures
/// as `client error (Connect)` and keeps the reason (refused, unknown host,
/// invalid certificate, …) in the source chain.
pub fn describe_error(error: &(dyn std::error::Error + 'static)) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !text.is_empty() && !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = cause.source();
    }
    message
}

pub type Result<T> = std::result::Result<T, PostGateError>;
