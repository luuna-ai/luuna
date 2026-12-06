//! The model engine behind the turn loop.
//!
//! [`AgentEngine`] takes one complete request and returns the provider's assistant message as the
//! exact bytes it sent. Phase 1 has one engine, [`AnthropicEngine`] (the Messages API,
//! non-streaming). Pi Durable, the Agent SDK or OpenRouter can be added behind the same trait.
//!
//! Content is carried as [`RawValue`] from the journal to the request body, so content blocks
//! (thinking blocks and their signatures included) are replayed exactly as they were received.

use crate::{AgentError, Code};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// A boxed future, as the engine trait returns.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One message of a request: a role and its content, replayed byte for byte.
#[derive(Debug, Serialize)]
pub struct RequestMessage {
    pub role: &'static str,
    pub content: Box<RawValue>,
}

/// One complete model request.
#[derive(Debug)]
pub struct ModelRequest {
    pub model: String,
    pub max_tokens: u64,
    pub system: String,
    /// The tool definitions the profile allows, as the client offered them.
    pub tools: Vec<Box<RawValue>>,
    pub messages: Vec<RequestMessage>,
    /// `low` .. `max`, sent as `output_config.effort`.
    pub effort: Option<String>,
    /// `{"type":"adaptive"}` or None.
    pub thinking: Option<Value>,
    /// The last request after the tool-round limit: the model may not call tools.
    pub tools_disabled: bool,
}

#[derive(Serialize)]
struct Effort<'a> {
    effort: &'a str,
}

#[derive(Serialize)]
struct ToolChoice {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct AnthropicBody<'a> {
    model: &'a str,
    max_tokens: u64,
    #[serde(skip_serializing_if = "str::is_empty")]
    system: &'a str,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    tools: &'a [Box<RawValue>],
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<ToolChoice>,
    messages: &'a [RequestMessage],
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<Effort<'a>>,
}

impl ModelRequest {
    /// The Messages API request body. Raw content is written unchanged.
    pub fn anthropic_body(&self) -> Result<Vec<u8>, AgentError> {
        let body = AnthropicBody {
            model: &self.model,
            max_tokens: self.max_tokens,
            system: &self.system,
            tools: &self.tools,
            tool_choice: (self.tools_disabled && !self.tools.is_empty())
                .then_some(ToolChoice { kind: "none" }),
            messages: &self.messages,
            thinking: self.thinking.as_ref(),
            output_config: self.effort.as_deref().map(|effort| Effort { effort }),
        };
        serde_json::to_vec(&body).map_err(|error| AgentError::internal(error.to_string()))
    }
}

/// The provider's assistant message, exactly as received.
#[derive(Debug)]
pub struct ModelResponse {
    pub raw: Box<RawValue>,
}

/// A `tool_use` block of a response.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    pub input: Value,
}

/// What the loop reads from a response; `content` is still the exact received bytes.
#[derive(Debug)]
pub struct Parsed {
    pub content: Box<RawValue>,
    pub stop_reason: String,
    pub usage: Value,
    pub tool_uses: Vec<ToolUse>,
    pub text: String,
}

#[derive(Deserialize)]
struct Envelope {
    content: Box<RawValue>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    role: Option<String>,
}

/// Reads an assistant message (a Messages API response body) without changing its bytes.
pub fn parse_message(raw: &RawValue) -> Result<Parsed, AgentError> {
    let envelope: Envelope = serde_json::from_str(raw.get()).map_err(|_| {
        AgentError::new(Code::ProviderError, "the provider's message has no content")
    })?;
    if envelope.role.as_deref().is_some_and(|r| r != "assistant") {
        return Err(AgentError::new(
            Code::ProviderError,
            "the provider's message is not an assistant message",
        ));
    }
    let blocks: Vec<Value> = serde_json::from_str(envelope.content.get()).map_err(|_| {
        AgentError::new(Code::ProviderError, "the provider's content is not a list")
    })?;
    let mut tool_uses = Vec::new();
    let mut text = String::new();
    for block in &blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_use") => {
                let id = block.get("id").and_then(Value::as_str);
                let name = block.get("name").and_then(Value::as_str);
                let (Some(id), Some(name)) = (id, name) else {
                    return Err(AgentError::new(
                        Code::ProviderError,
                        "a tool_use block has no id or name",
                    ));
                };
                tool_uses.push(ToolUse {
                    id: id.to_string(),
                    name: name.to_string(),
                    input: block.get("input").cloned().unwrap_or(Value::Null),
                });
            }
            Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            _ => {}
        }
    }
    Ok(Parsed {
        content: envelope.content,
        stop_reason: envelope.stop_reason.unwrap_or_else(|| "end_turn".into()),
        usage: envelope
            .usage
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Default::default())),
        tool_uses,
        text,
    })
}

/// A model engine. `send` makes one logical request (retrying transient failures itself) and
/// returns the assistant message's exact bytes. Errors carry `provider_error` or
/// `model_retry_exhausted` and never include response bodies.
pub trait AgentEngine: Send + Sync {
    /// The provider this engine serves (`anthropic`).
    fn provider(&self) -> &'static str;
    fn send<'a>(
        &'a self,
        request: &'a ModelRequest,
    ) -> BoxFuture<'a, Result<ModelResponse, AgentError>>;
}

/// Retry rules (Daily Workspace's `RetryingAgentTransport`): 408, 409, 429, 5xx and 529 are
/// retried at most `max_retries` times; `retry-after-ms`/`retry-after` and `x-should-retry` are
/// honoured; a 429 without `retry-after` is final (a spent cap, not a burst limit).
#[derive(Clone, Debug)]
pub struct RetryPolicy {
    pub max_retries: u32,
    /// The first backoff when the server gives no advice; doubled each retry.
    pub base_delay: Duration,
    pub max_delay: Duration,
    /// The longest `retry-after` honoured; a longer one makes the failure final.
    pub max_retry_after: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 2,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(8),
            max_retry_after: Duration::from_secs(60),
        }
    }
}

/// Whether a status may be retried.
pub fn retryable_status(status: u16) -> bool {
    matches!(status, 408 | 409 | 429 | 500..=599)
}

/// The server's retry advice, if any.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(ms) = text("retry-after-ms").and_then(|v| v.trim().parse::<f64>().ok()) {
        if ms.is_finite() && ms >= 0.0 {
            return Some(Duration::from_millis(ms as u64));
        }
    }
    text("retry-after")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64)
}

/// The Anthropic Messages API engine (non-streaming). The stored message is the response body
/// exactly as received. A request that times out fails the turn with `provider_error` and is
/// never retried; the runtime gives one request 30 minutes.
pub struct AnthropicEngine {
    client: reqwest::Client,
    url: String,
    api_key: Option<String>,
    policy: RetryPolicy,
}

impl std::fmt::Debug for AnthropicEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicEngine")
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<set>"))
            .finish()
    }
}

/// The public Messages API endpoint.
pub const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

fn install_crypto_provider() {
    static INSTALLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INSTALLED.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

impl AnthropicEngine {
    /// `url` is the full Messages endpoint; `api_key` comes from the runtime's credential chain
    /// (ADR 0070). A missing key fails each request with `provider_error`.
    pub fn new(
        url: &str,
        api_key: Option<String>,
        policy: RetryPolicy,
        timeout: Duration,
    ) -> Result<Self, AgentError> {
        install_crypto_provider();
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent("luuna-runtime")
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                AgentError::internal(format!("cannot build the HTTP client: {error}"))
            })?;
        Ok(Self {
            client,
            url: url.to_string(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            policy,
        })
    }

    /// The key from the runtime's environment: `LUUNA_PI_ANTHROPIC_API_KEY`, else
    /// `ANTHROPIC_API_KEY` (the alias wins, as for Pi).
    pub fn key_from_env() -> Option<String> {
        ["LUUNA_PI_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
    }

    async fn attempt(&self, body: &[u8]) -> Result<ModelResponse, Failure> {
        let key = self.api_key.as_deref().ok_or(Failure::Final(
            "no Anthropic API key is configured for the runtime (ANTHROPIC_API_KEY)".into(),
        ))?;
        let response = self
            .client
            .post(&self.url)
            .header("x-api-key", key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("content-type", "application/json")
            .body(body.to_vec())
            .send()
            .await
            .map_err(|error| {
                // reqwest reports URLs and kinds, never headers or bodies.
                if error.is_timeout() {
                    return timed_out();
                }
                let kind = if error.is_connect() {
                    "could not connect"
                } else {
                    "failed"
                };
                Failure::Retry(format!("the Anthropic request {kind}"), None)
            })?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = response.bytes().await.map_err(|error| {
            if error.is_timeout() {
                timed_out()
            } else {
                Failure::Retry("the Anthropic response was cut off".into(), None)
            }
        })?;
        if (200..300).contains(&status) {
            let text = String::from_utf8(bytes.to_vec())
                .map_err(|_| Failure::Final("the Anthropic response is not UTF-8".into()))?;
            let raw = RawValue::from_string(text)
                .map_err(|_| Failure::Final("the Anthropic response is not JSON".into()))?;
            parse_message(&raw).map_err(|e| Failure::Final(e.message))?;
            return Ok(ModelResponse { raw });
        }
        // The body can echo request content: only the status is reported.
        let message = format!("Anthropic answered {status}");
        let advice = retry_after(&headers);
        let should = headers
            .get("x-should-retry")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.eq_ignore_ascii_case("true"));
        let retry = match should {
            Some(flag) => flag,
            None if status == 429 && advice.is_none() => false,
            None => retryable_status(status),
        };
        if retry {
            Err(Failure::Retry(message, advice))
        } else {
            Err(Failure::Final(message))
        }
    }
}

enum Failure {
    Retry(String, Option<Duration>),
    Final(String),
}

/// A timeout is final, never retried: the provider may still be generating (and billing) the
/// answer, so a retry could pay for it again.
fn timed_out() -> Failure {
    Failure::Final("the Anthropic request timed out (not retried)".into())
}

impl AgentEngine for AnthropicEngine {
    fn provider(&self) -> &'static str {
        "anthropic"
    }

    fn send<'a>(
        &'a self,
        request: &'a ModelRequest,
    ) -> BoxFuture<'a, Result<ModelResponse, AgentError>> {
        Box::pin(async move {
            let body = request.anthropic_body()?;
            let mut retries = 0;
            loop {
                match self.attempt(&body).await {
                    Ok(response) => return Ok(response),
                    Err(Failure::Final(message)) => {
                        return Err(AgentError::new(Code::ProviderError, message))
                    }
                    Err(Failure::Retry(message, advice)) => {
                        if retries >= self.policy.max_retries {
                            return Err(AgentError::new(
                                Code::ModelRetryExhausted,
                                format!("{message} after {} retries", retries),
                            ));
                        }
                        let wait = match advice {
                            Some(wait) if wait > self.policy.max_retry_after => {
                                return Err(AgentError::new(Code::ProviderError, message))
                            }
                            Some(wait) => wait,
                            None => self
                                .policy
                                .base_delay
                                .saturating_mul(1 << retries.min(16))
                                .min(self.policy.max_delay),
                        };
                        retries += 1;
                        tokio::time::sleep(wait).await;
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_replays_raw_content_exactly() {
        let content = RawValue::from_string(
            r#"[ {"signature":"sigé==" , "type":"thinking","thinking":"x"} ]"#.to_string(),
        )
        .unwrap();
        let request = ModelRequest {
            model: "m".into(),
            max_tokens: 10,
            system: String::new(),
            tools: vec![],
            messages: vec![RequestMessage {
                role: "assistant",
                content,
            }],
            effort: Some("high".into()),
            thinking: Some(serde_json::json!({"type":"adaptive"})),
            tools_disabled: true,
        };
        let body = String::from_utf8(request.anthropic_body().unwrap()).unwrap();
        assert!(body.contains(
            r#""content":[ {"signature":"sigé==" , "type":"thinking","thinking":"x"} ]"#
        ));
        assert!(body.contains(r#""output_config":{"effort":"high"}"#));
        assert!(!body.contains("system"));
        assert!(!body.contains("tool_choice"), "no tools, no tool_choice");
    }

    #[test]
    fn parse_keeps_content_bytes() {
        let raw = RawValue::from_string(
            r#"{"id":"m1","type":"message","role":"assistant","content":[{"type":"text","text":"hi"},{"type":"tool_use","id":"t1","name":"search","input":{"q":1}}],"stop_reason":"tool_use","usage":{"input_tokens":3,"output_tokens":4}}"#.into(),
        )
        .unwrap();
        let parsed = parse_message(&raw).unwrap();
        assert_eq!(parsed.text, "hi");
        assert_eq!(parsed.tool_uses[0].name, "search");
        assert_eq!(parsed.stop_reason, "tool_use");
        assert!(parsed.content.get().starts_with(r#"[{"type":"text""#));
    }
}
