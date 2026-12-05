//! Protocol error codes. A message never carries content (no user text, no response body).

use serde::Serialize;

/// The protocol's error codes (`docs/APP-AGENT-PROTOCOL.md`, "Error codes").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Unauthorized,
    ProtocolUnsupported,
    UnknownType,
    BadRequest,
    NotFound,
    ToolNotAllowed,
    ProfileInvalid,
    SealKeyMismatch,
    ContextChanged,
    Busy,
    ModelRetryExhausted,
    ProviderError,
    /// The model still asked for tools after the last allowed round (amendment A2).
    ToolLimit,
    /// The model stopped for `refusal`, `max_tokens` or `model_context_window_exceeded`; the
    /// turn is excluded from replay (amendment A3).
    Stopped,
    Internal,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Unauthorized => "unauthorized",
            Code::ProtocolUnsupported => "protocol_unsupported",
            Code::UnknownType => "unknown_type",
            Code::BadRequest => "bad_request",
            Code::NotFound => "not_found",
            Code::ToolNotAllowed => "tool_not_allowed",
            Code::ProfileInvalid => "profile_invalid",
            Code::SealKeyMismatch => "seal_key_mismatch",
            Code::ContextChanged => "context_changed",
            Code::Busy => "busy",
            Code::ModelRetryExhausted => "model_retry_exhausted",
            Code::ProviderError => "provider_error",
            Code::ToolLimit => "tool_limit",
            Code::Stopped => "stopped",
            Code::Internal => "internal",
        }
    }
}

/// An error with its protocol code and a content-free message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentError {
    pub code: Code,
    pub message: String,
}

impl AgentError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(Code::BadRequest, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Code::Internal, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(Code::NotFound, message)
    }
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for AgentError {}

impl From<rusqlite::Error> for AgentError {
    fn from(error: rusqlite::Error) -> Self {
        // SQLite errors name tables and constraints, never row content.
        AgentError::internal(format!("journal: {error}"))
    }
}
