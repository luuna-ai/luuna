//! The model engine behind the turn loop.
//!
//! [`AgentEngine`] takes one complete request and returns the provider's assistant message as the
//! exact bytes it sent. [`MessagesEngine`] speaks the Messages API (non-streaming) to one of two
//! providers ([`Provider`]): Anthropic, or OpenRouter's Anthropic-compatible endpoint (A13). Pi
//! Durable or the Agent SDK can be added behind the same trait.
//!
//! Content is carried as [`RawValue`] from the journal to the request body. For Anthropic every
//! content block (thinking blocks and their signatures included) is replayed exactly as it was
//! received. For OpenRouter, thinking is never requested and any `thinking` or
//! `redacted_thinking` block is left out of what is replayed: the models behind OpenRouter do not
//! all return signed thinking, and an unsigned block sent back would be refused.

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
    /// OpenRouter's provider routing preferences (A14). Never sent to Anthropic.
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<ProviderRouting>,
}

/// OpenRouter routes only to providers that do not store or train on prompts (A14). Its default,
/// `allow`, would let note text reach a provider that keeps it.
#[derive(Serialize)]
struct ProviderRouting {
    data_collection: &'static str,
}

/// Assistant content block types that are never replayed to OpenRouter.
const THINKING_BLOCKS: &[&str] = &["thinking", "redacted_thinking"];

impl ModelRequest {
    /// The request body for `provider`.
    pub fn body(&self, provider: Provider) -> Result<Vec<u8>, AgentError> {
        match provider {
            Provider::Anthropic => self.anthropic_body(),
            Provider::OpenRouter => self.openrouter_body(),
        }
    }

    /// OpenRouter's Messages body: no `thinking` and no `output_config` (Claude-only controls,
    /// as Daily Workspace's own OpenRouter client), and no thinking blocks in replayed assistant
    /// messages. Every other block is written unchanged.
    pub fn openrouter_body(&self) -> Result<Vec<u8>, AgentError> {
        let mut messages = Vec::with_capacity(self.messages.len());
        for message in &self.messages {
            if message.role != "assistant" {
                messages.push(RequestMessage {
                    role: message.role,
                    content: message.content.to_owned(),
                });
                continue;
            }
            let blocks: Vec<&RawValue> = serde_json::from_str(message.content.get())
                .map_err(|_| AgentError::internal("a stored assistant message is not a list"))?;
            let kept: Vec<&RawValue> = blocks
                .into_iter()
                .filter(|block| {
                    #[derive(Deserialize)]
                    struct Kind<'a> {
                        #[serde(rename = "type", borrow)]
                        kind: Option<&'a str>,
                    }
                    let kind = serde_json::from_str::<Kind>(block.get())
                        .ok()
                        .and_then(|k| k.kind);
                    !kind.is_some_and(|k| THINKING_BLOCKS.contains(&k))
                })
                .collect();
            if kept.is_empty() {
                // A message that held only thinking says nothing to replay.
                continue;
            }
            let content = serde_json::value::to_raw_value(&kept)
                .map_err(|error| AgentError::internal(error.to_string()))?;
            messages.push(RequestMessage {
                role: "assistant",
                content,
            });
        }
        let body = AnthropicBody {
            model: &self.model,
            max_tokens: self.max_tokens,
            system: &self.system,
            tools: &self.tools,
            tool_choice: (self.tools_disabled && !self.tools.is_empty())
                .then_some(ToolChoice { kind: "none" }),
            messages: &messages,
            thinking: None,
            output_config: None,
            provider: Some(ProviderRouting {
                data_collection: "deny",
            }),
        };
        serde_json::to_vec(&body).map_err(|error| AgentError::internal(error.to_string()))
    }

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
            provider: None,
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
    /// The provider this engine serves (`anthropic` or `openrouter`).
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

/// A model provider with a Messages API engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    /// Anthropic's Messages API (`x-api-key`, `anthropic-version`).
    Anthropic,
    /// OpenRouter's Anthropic-compatible Messages API (`Authorization: Bearer`), A13.
    OpenRouter,
}

impl Provider {
    /// Every provider, as profiles and `open.provider` name them.
    pub const ALL: [Provider; 2] = [Provider::Anthropic, Provider::OpenRouter];

    /// The protocol name: `anthropic` or `openrouter`.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenRouter => "openrouter",
        }
    }

    /// The provider called `name`, if there is one.
    pub fn from_name(name: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.name() == name)
    }

    /// How messages name it.
    pub fn label(self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic",
            Provider::OpenRouter => "OpenRouter",
        }
    }

    /// The public Messages endpoint.
    pub fn url(self) -> &'static str {
        match self {
            Provider::Anthropic => ANTHROPIC_URL,
            Provider::OpenRouter => OPENROUTER_URL,
        }
    }

    /// The runtime environment variables that may hold its key, alias first (as for Pi).
    pub fn key_variables(self) -> [&'static str; 2] {
        match self {
            Provider::Anthropic => ["LUUNA_PI_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"],
            Provider::OpenRouter => ["LUUNA_PI_OPENROUTER_API_KEY", "OPENROUTER_API_KEY"],
        }
    }

    /// Whether `model` is shaped like this provider's ids: OpenRouter ids are `vendor/model`
    /// slugs (a leading `~` marks an alias), Anthropic ids have no `/`.
    pub fn accepts_model(self, model: &str) -> bool {
        match self {
            Provider::Anthropic => !model.contains('/'),
            Provider::OpenRouter => model.contains('/'),
        }
    }
}

/// A Messages API engine (non-streaming) for one [`Provider`]. The stored message is the
/// response body exactly as received. A request that times out fails the turn with
/// `provider_error` and is never retried; the runtime gives one request 30 minutes.
pub struct MessagesEngine {
    provider: Provider,
    client: reqwest::Client,
    url: String,
    api_key: Option<String>,
    policy: RetryPolicy,
}

/// The Anthropic engine is a [`MessagesEngine`] built with [`MessagesEngine::new`].
pub type AnthropicEngine = MessagesEngine;

impl std::fmt::Debug for MessagesEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessagesEngine")
            .field("provider", &self.provider)
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<set>"))
            .finish()
    }
}

/// The public Messages API endpoint.
pub const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// OpenRouter's Anthropic-compatible Messages endpoint.
pub const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/messages";

fn install_crypto_provider() {
    static INSTALLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INSTALLED.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

impl MessagesEngine {
    /// The Anthropic engine. `url` is the full Messages endpoint; `api_key` comes from the
    /// runtime's credential chain (ADR 0070). A missing key fails each request with
    /// `provider_error`.
    pub fn new(
        url: &str,
        api_key: Option<String>,
        policy: RetryPolicy,
        timeout: Duration,
    ) -> Result<Self, AgentError> {
        Self::for_provider(Provider::Anthropic, url, api_key, policy, timeout)
    }

    /// The engine for `provider` at `url`.
    pub fn for_provider(
        provider: Provider,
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
            provider,
            client,
            url: url.to_string(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            policy,
        })
    }

    /// The Anthropic key from the runtime's environment: `LUUNA_PI_ANTHROPIC_API_KEY`, else
    /// `ANTHROPIC_API_KEY` (the alias wins, as for Pi).
    pub fn key_from_env() -> Option<String> {
        Self::provider_key_from_env(Provider::Anthropic)
    }

    /// `provider`'s key from the runtime's environment (alias first).
    pub fn provider_key_from_env(provider: Provider) -> Option<String> {
        provider
            .key_variables()
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
    }

    async fn attempt(&self, body: &[u8]) -> Result<ModelResponse, Failure> {
        let label = self.provider.label();
        let key = self.api_key.as_deref().ok_or_else(|| {
            Failure::Final(format!(
                "no {label} API key is configured for the runtime ({}); run `lu auth set {}` and restart the runtime",
                self.provider.key_variables()[1],
                self.provider.key_variables()[1]
            ))
        })?;
        let request = self.client.post(&self.url);
        let request = match self.provider {
            Provider::Anthropic => request
                .header("x-api-key", key)
                .header("anthropic-version", ANTHROPIC_VERSION),
            Provider::OpenRouter => request.bearer_auth(key),
        };
        let response = request
            .header("content-type", "application/json")
            .body(body.to_vec())
            .send()
            .await
            .map_err(|error| {
                // reqwest reports URLs and kinds, never headers or bodies.
                if error.is_timeout() {
                    return timed_out(label);
                }
                let kind = if error.is_connect() {
                    "could not connect"
                } else {
                    "failed"
                };
                Failure::Retry(format!("the {label} request {kind}"), None)
            })?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = response.bytes().await.map_err(|error| {
            if error.is_timeout() {
                timed_out(label)
            } else {
                Failure::Retry(format!("the {label} response was cut off"), None)
            }
        })?;
        if (200..300).contains(&status) {
            let text = String::from_utf8(bytes.to_vec())
                .map_err(|_| Failure::Final(format!("the {label} response is not UTF-8")))?;
            let raw = RawValue::from_string(text)
                .map_err(|_| Failure::Final(format!("the {label} response is not JSON")))?;
            parse_message(&raw).map_err(|e| Failure::Final(e.message))?;
            return Ok(ModelResponse { raw });
        }
        // The body can echo request content: only the status is reported.
        let message = format!("{label} answered {status}");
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
fn timed_out(label: &str) -> Failure {
    Failure::Final(format!("the {label} request timed out (not retried)"))
}

impl AgentEngine for MessagesEngine {
    fn provider(&self) -> &'static str {
        self.provider.name()
    }

    fn send<'a>(
        &'a self,
        request: &'a ModelRequest,
    ) -> BoxFuture<'a, Result<ModelResponse, AgentError>> {
        Box::pin(async move {
            let body = request.body(self.provider)?;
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
    fn openrouter_body_drops_thinking_and_claude_controls_only() {
        let assistant = |text: &str| RequestMessage {
            role: "assistant",
            content: RawValue::from_string(text.to_string()).unwrap(),
        };
        let request = ModelRequest {
            model: "deepseek/deepseek-v4-flash".into(),
            max_tokens: 10,
            system: String::new(),
            tools: vec![],
            messages: vec![
                RequestMessage {
                    role: "user",
                    content: RawValue::from_string(r#"[{"type":"thinking","x":1}]"#.into())
                        .unwrap(),
                },
                assistant(r#"[{"type":"redacted_thinking","data":"z"}]"#),
                assistant(
                    r#"[{"type":"thinking","thinking":"t","signature":"s"},{"type":"text","text":"é"}]"#,
                ),
            ],
            effort: Some("high".into()),
            thinking: Some(serde_json::json!({"type":"adaptive"})),
            tools_disabled: false,
        };
        let body = String::from_utf8(request.openrouter_body().unwrap()).unwrap();
        assert_eq!(
            body,
            r#"{"model":"deepseek/deepseek-v4-flash","max_tokens":10,"messages":[{"role":"user","content":[{"type":"thinking","x":1}]},{"role":"assistant","content":[{"type":"text","text":"é"}]}],"provider":{"data_collection":"deny"}}"#,
            "user content unchanged, a thinking-only message dropped, no thinking or effort, \
             only providers that don't collect data (A14)"
        );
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
